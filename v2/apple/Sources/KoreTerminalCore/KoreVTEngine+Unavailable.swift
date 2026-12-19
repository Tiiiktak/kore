#if targetEnvironment(simulator) && arch(x86_64)
import Foundation
import KoreProtocol

/// Stand-in for builds without a libghostty-vt slice (the x86_64 iOS
/// simulator; the 1.1.0 xcframework ships arm64 simulator only). It keeps the
/// public API so callers compile everywhere; check `isSupported` and fall
/// back to the ANSI renderer. It tracks size, title and cwd from snapshots
/// but does not parse the byte stream.
public final class KoreVTEngine {
    public static let isSupported = false
    public static var libraryVersion: String { "unavailable" }

    public private(set) var cols: Int
    public private(set) var rows: Int
    public let scrollback: Int
    public let theme: KoreVTTheme
    public private(set) var title = ""
    public private(set) var cwd = ""
    public private(set) var modeBits: UInt32 = 0
    public private(set) var cursorPosition = KoreVTPoint(row: 0, col: 0)

    public var isAlternateScreen: Bool { modeBits & KoreTerminalMode.altScreen != 0 }
    public var scrollbackRowCount: Int { 0 }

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
        modeBits = 0
        cursorPosition = KoreVTPoint(row: 0, col: 0)
    }

    public func apply(_ snapshot: ViewportSnapshot) {
        reset()
        if snapshot.size.cols > 0 && snapshot.size.rows > 0 {
            resize(cols: Int(snapshot.size.cols), rows: Int(snapshot.size.rows))
        }
        title = snapshot.title
        cwd = snapshot.cwd
        modeBits = snapshot.modeBits
        cursorPosition = KoreVTPoint(row: Int(snapshot.cursor.y), col: Int(snapshot.cursor.x))
    }

    public func snapshotGrid() -> KoreTerminalGrid {
        var grid = KoreTerminalGrid(cols: cols, rows: rows,
                                    defaultForeground: theme.foreground, defaultBackground: theme.background)
        grid.modeBits = modeBits
        grid.isAlternateScreen = isAlternateScreen
        grid.title = title
        grid.cwd = cwd
        grid.cursor = KoreGridCursor(col: cursorPosition.col, row: cursorPosition.row,
                                     visible: modeBits & KoreTerminalMode.cursorVisible != 0)
        return grid
    }

    public func historyRows(_ range: Range<Int>) -> [[KoreCell]] { [] }

    public func text(from start: KoreVTPoint, to end: KoreVTPoint, in space: KoreVTCoordinateSpace = .screen,
                     rectangle: Bool = false, unwrap: Bool = true) -> String? { nil }

    public func viewportText() -> String { "" }
}
#endif
