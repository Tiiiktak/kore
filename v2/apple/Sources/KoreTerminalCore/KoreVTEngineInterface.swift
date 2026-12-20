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
    func takePrunedRowCount() -> Int?

    func snapshotGrid() -> KoreTerminalGrid
    func historyRows(_ range: Range<Int>) -> [[KoreCell]]
    func text(from start: KoreVTPoint, to end: KoreVTPoint, in space: KoreVTCoordinateSpace,
              rectangle: Bool, unwrap: Bool) -> String?
    func viewportText() -> String

    /// Whether a mouse tracking mode (9, 1000, 1002 or 1003) is on.
    var reportsMouse: Bool { get }
    /// Whether DEC focus reporting (mode 1004) is enabled.
    var focusReportingEnabled: Bool { get }
    /// Encodes one mouse event at a 0-based screen cell, clamped into the
    /// grid first. `button` nil is motion with no button; `buttonsHeld` says
    /// whether any button is down (drag reporting in mode 1002). Returns
    /// empty data when the current modes do not report the event.
    func encodeMouse(_ action: KoreMouseAction, button: KoreMouseButton?, cell: KoreGridPoint,
                     modifiers: KoreMouseModifiers, buttonsHeld: Bool) -> Data
    /// Wheel input for `lines` notches (positive scrolls toward older output).
    /// With mouse reporting on: wheel presses at `cell` (empty when the mode
    /// does not report wheels). Otherwise, on the alternate screen with
    /// alternate scroll (1007) set: arrow keys honouring DECCKM. Otherwise
    /// nil, and the caller scrolls its own view.
    func encodeWheel(lines: Int, cell: KoreGridPoint, modifiers: KoreMouseModifiers) -> Data?

    /// Encodes one key for the PTY, honouring the terminal's key modes
    /// (DECCKM, keypad, alt-esc-prefix, modifyOtherKeys, kitty flags) and
    /// the app's Option-as-Alt setting. Empty when the key sends nothing.
    func encodeKey(_ event: KoreKeyEvent, optionAsAlt: KoreOptionAsAlt) -> Data
    /// Clipboard text for the PTY: control characters neutralised, framed
    /// as a bracketed paste when mode 2004 is on.
    func encodePaste(_ text: String) -> Data
}
