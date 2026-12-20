import Foundation
import KoreProtocol

#if targetEnvironment(simulator) && arch(x86_64)
/// libghostty-vt 1.1.0 ships no x86_64 iOS simulator slice, so on that slice
/// `KoreVTEngine` is the stub below and `KoreVTEngine.isSupported` is false.
public typealias KoreVTEngine = KoreVTUnavailableEngine
#endif

/// Stand-in for builds without a libghostty-vt slice (the x86_64 iOS
/// simulator; the 1.1.0 xcframework ships arm64 simulator only), where it is
/// `KoreVTEngine`. It is compiled on every platform so its API is checked
/// against the real engine through `KoreVTEngineInterface`.
///
/// `isSupported` is false: the engine tracks size, title, cwd, mode bits and
/// cursor from snapshots but does not parse the byte stream, so grids are
/// blank. Fall back to the ANSI renderer when you see it.
public final class KoreVTUnavailableEngine: KoreVTEngineInterface {
    public static let isSupported = false
    public static var libraryVersion: String { "unavailable" }

    public private(set) var cols: Int
    public private(set) var rows: Int
    public let scrollback: Int
    public let theme: KoreVTTheme
    public private(set) var title = ""
    public private(set) var cwd = ""
    /// Starts with the modes a fresh libghostty terminal reports.
    public private(set) var modeBits = KoreVTUnavailableEngine.defaultModeBits
    public private(set) var cursorPosition = KoreVTPoint(row: 0, col: 0)
    private var cursorShape = KoreCursorShape.block
    private var cursorBlinking = false

    private static let defaultModeBits = KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap

    public var isAlternateScreen: Bool { modeBits & KoreTerminalMode.altScreen != 0 }
    public var scrollbackRowCount: Int { 0 }
    public func takePrunedRowCount() -> Int? { 0 }

    public init(cols: Int, rows: Int, scrollback: Int = 10_000, theme: KoreVTTheme = .kore,
                cellPixelWidth: Int = 8, cellPixelHeight: Int = 16) {
        self.cols = min(max(cols, 1), Int(UInt16.max))
        self.rows = min(max(rows, 1), Int(UInt16.max))
        self.scrollback = max(0, scrollback)
        self.theme = theme
    }

    public convenience init(snapshot: ViewportSnapshot, scrollback: Int = 10_000, theme: KoreVTTheme = .kore) {
        self.init(cols: Int(snapshot.size.cols), rows: Int(snapshot.size.rows), scrollback: scrollback, theme: theme)
        apply(snapshot)
    }

    public func feed(_ bytes: Data) {}
    public func feed(_ bytes: [UInt8]) {}
    public func feed(_ text: String) {}

    public func resize(cols: Int, rows: Int, cellPixelWidth: Int? = nil, cellPixelHeight: Int? = nil) {
        self.cols = min(max(cols, 1), Int(UInt16.max))
        self.rows = min(max(rows, 1), Int(UInt16.max))
    }

    public func reset() {
        title = ""
        cwd = ""
        modeBits = Self.defaultModeBits
        cursorPosition = KoreVTPoint(row: 0, col: 0)
        cursorShape = .block
        cursorBlinking = false
    }

    public func apply(_ snapshot: ViewportSnapshot) {
        reset()
        if snapshot.size.cols > 0 && snapshot.size.rows > 0 {
            resize(cols: Int(snapshot.size.cols), rows: Int(snapshot.size.rows))
        }
        title = snapshot.title
        cwd = snapshot.cwd
        // Same results as KoreVTEngine.apply: the cursor's own visibility
        // wins over the mode bit, canonicalEcho is not VT state, the cursor
        // is clamped to the screen, and `style` is a DECSCUSR parameter.
        var bits = snapshot.modeBits & ~(KoreTerminalMode.cursorVisible | KoreTerminalMode.canonicalEcho)
        if snapshot.cursor.visible { bits |= KoreTerminalMode.cursorVisible }
        modeBits = bits
        cursorPosition = KoreVTPoint(row: min(Int(snapshot.cursor.y), rows - 1),
                                     col: min(Int(snapshot.cursor.x), cols - 1))
        switch snapshot.cursor.style {
        case 1, 2: cursorShape = .block
        case 3, 4: cursorShape = .underline
        case 5, 6: cursorShape = .bar
        default: break
        }
        if (1...6).contains(snapshot.cursor.style) {
            cursorBlinking = snapshot.cursor.style % 2 == 1
        }
    }

    public func snapshotGrid() -> KoreTerminalGrid {
        var grid = KoreTerminalGrid(cols: cols, rows: rows,
                                    defaultForeground: theme.foreground, defaultBackground: theme.background)
        grid.modeBits = modeBits
        grid.isAlternateScreen = isAlternateScreen
        grid.title = title
        grid.cwd = cwd
        grid.cursor = KoreGridCursor(col: cursorPosition.col, row: cursorPosition.row,
                                     visible: modeBits & KoreTerminalMode.cursorVisible != 0,
                                     shape: cursorShape, blinking: cursorBlinking)
        return grid
    }

    public func historyRows(_ range: Range<Int>) -> [[KoreCell]] { [] }

    public func text(from start: KoreVTPoint, to end: KoreVTPoint, in space: KoreVTCoordinateSpace = .screen,
                     rectangle: Bool = false, unwrap: Bool = true) -> String? { nil }

    public func viewportText() -> String { "" }

    /// The stub parses no mode changes, so it never reports the mouse.
    public var reportsMouse: Bool { false }
    public var focusReportingEnabled: Bool { modeBits & KoreTerminalMode.focusEvents != 0 }

    public func encodeMouse(_ action: KoreMouseAction, button: KoreMouseButton?, cell: KoreGridPoint,
                            modifiers: KoreMouseModifiers = [], buttonsHeld: Bool = false) -> Data { Data() }

    /// Always nil: the caller scrolls its own view.
    public func encodeWheel(lines: Int, cell: KoreGridPoint, modifiers: KoreMouseModifiers = []) -> Data? { nil }

    /// Legacy encoding from the snapshot's mode bits (DECCKM, kitty on/off).
    public func encodeKey(_ event: KoreKeyEvent, optionAsAlt: KoreOptionAsAlt = .none) -> Data {
        KoreKeyEncoder(options: KoreKeyEncoderOptions(modeBits: modeBits), optionAsAlt: optionAsAlt).encode(event)
    }

    public func encodePaste(_ text: String) -> Data {
        KoreTerminalPaste.encode(text, bracketed: modeBits & KoreTerminalMode.bracketedPaste != 0)
    }
}
