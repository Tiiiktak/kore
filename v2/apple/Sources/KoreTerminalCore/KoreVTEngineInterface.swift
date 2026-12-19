import Foundation
import KoreProtocol

/// The public API of `KoreVTEngine`.
///
/// Both the libghostty-vt engine and `KoreVTUnavailableEngine` (the stand-in
/// for builds without a libghostty-vt slice) conform, so the compiler rejects
/// a signature that drifts between them. Add new public engine API here first.
///
/// Requirements cannot carry default arguments; the concrete types keep the
/// defaults (`scrollback: 10_000`, `theme: .kore`, ...).
public protocol KoreVTEngineInterface: AnyObject {
    /// False when the build has no libghostty-vt and the engine is a stub
    /// that never parses bytes. Check it before relying on grid contents.
    static var isSupported: Bool { get }
    static var libraryVersion: String { get }

    var cols: Int { get }
    var rows: Int { get }
    var scrollback: Int { get }
    var theme: KoreVTTheme { get }

    init(cols: Int, rows: Int, scrollback: Int, theme: KoreVTTheme, cellPixelWidth: Int, cellPixelHeight: Int)
    init(snapshot: ViewportSnapshot, scrollback: Int, theme: KoreVTTheme)

    func feed(_ bytes: Data)
    func feed(_ bytes: [UInt8])
    func feed(_ text: String)
    func resize(cols: Int, rows: Int, cellPixelWidth: Int?, cellPixelHeight: Int?)
    func reset()
    func apply(_ snapshot: ViewportSnapshot)

    var title: String { get }
    var cwd: String { get }
    var isAlternateScreen: Bool { get }
    var modeBits: UInt32 { get }
    var cursorPosition: KoreVTPoint { get }
    var scrollbackRowCount: Int { get }

    func snapshotGrid() -> KoreTerminalGrid
    func historyRows(_ range: Range<Int>) -> [[KoreCell]]
    func text(from start: KoreVTPoint, to end: KoreVTPoint, in space: KoreVTCoordinateSpace,
              rectangle: Bool, unwrap: Bool) -> String?
    func viewportText() -> String
}
