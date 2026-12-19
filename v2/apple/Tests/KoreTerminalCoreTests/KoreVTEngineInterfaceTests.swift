import XCTest
import KoreProtocol
import KoreTerminalCore

/// The x86_64 iOS simulator build swaps `KoreVTEngine` for
/// `KoreVTUnavailableEngine`. These tests compile both against the same call
/// sites so a signature that exists on only one fails to build here, on any
/// platform.
final class KoreVTEngineInterfaceTests: XCTestCase {
    private func snapshot() throws -> ViewportSnapshot {
        let json = #"{"size":{"cols":12,"rows":3},"cursor":{"x":4,"y":1,"visible":true,"style":0},"mode_bits":3,"seq":9,"scrollback_lines":0,"title":"t","cwd":"/tmp","viewport_ansi":"hi"}"#
        return try JSONDecoder().decode(ViewportSnapshot.self, from: Data(json.utf8))
    }

    /// Calls every requirement with explicit arguments.
    private func exercise<Engine: KoreVTEngineInterface>(_ type: Engine.Type) throws -> Engine {
        _ = Engine.isSupported
        _ = Engine.libraryVersion
        let engine = Engine(cols: 10, rows: 2, scrollback: 100, theme: .kore, cellPixelWidth: 8, cellPixelHeight: 16)
        engine.feed(Data("a".utf8))
        engine.feed([0x62])
        engine.feed("c")
        engine.resize(cols: 12, rows: 3, cellPixelWidth: nil, cellPixelHeight: nil)
        engine.reset()
        engine.apply(try snapshot())
        _ = (engine.cols, engine.rows, engine.scrollback, engine.theme)
        _ = (engine.title, engine.cwd, engine.isAlternateScreen, engine.modeBits)
        _ = (engine.cursorPosition, engine.scrollbackRowCount)
        _ = engine.snapshotGrid()
        _ = engine.historyRows(0..<1)
        _ = engine.text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: 0, col: 1), in: .viewport,
                        rectangle: false, unwrap: true)
        _ = engine.viewportText()
        return Engine(snapshot: try snapshot(), scrollback: 100, theme: .kore)
    }

    func testBothEnginesConformToTheSharedInterface() throws {
        let real = try exercise(KoreVTEngine.self)
        let stub = try exercise(KoreVTUnavailableEngine.self)
        XCTAssertEqual(real.cols, stub.cols)
        XCTAssertEqual(real.rows, stub.rows)
        XCTAssertEqual(real.title, stub.title)
        XCTAssertEqual(real.cwd, stub.cwd)
        XCTAssertEqual(real.cursorPosition, stub.cursorPosition)
    }

    /// Protocol requirements cannot carry default arguments, so check the
    /// shortened call sites callers use on both concrete types.
    func testDefaultArgumentsMatch() throws {
        let real = KoreVTEngine(cols: 4, rows: 2)
        let stub = KoreVTUnavailableEngine(cols: 4, rows: 2)
        XCTAssertEqual(real.scrollback, stub.scrollback)
        XCTAssertEqual(real.theme.foreground, stub.theme.foreground)
        real.resize(cols: 5, rows: 3)
        stub.resize(cols: 5, rows: 3)
        _ = real.text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: 0, col: 1))
        _ = stub.text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: 0, col: 1))
        XCTAssertEqual(KoreVTEngine(snapshot: try snapshot()).scrollback,
                       KoreVTUnavailableEngine(snapshot: try snapshot()).scrollback)
    }

    func testUnavailableEngineReportsUnsupportedAndBlankGrids() throws {
        XCTAssertFalse(KoreVTUnavailableEngine.isSupported)
        let engine = KoreVTUnavailableEngine(snapshot: try snapshot())
        engine.feed("ignored")
        let grid = engine.snapshotGrid()
        XCTAssertEqual(grid.cols, 12)
        XCTAssertEqual(grid.rows, 3)
        XCTAssertTrue(grid.cells.allSatisfy { $0 == .blank })
        XCTAssertEqual(grid.title, "t")
        XCTAssertEqual(grid.cursor.row, 1)
        XCTAssertEqual(grid.cursor.col, 4)
        XCTAssertEqual(engine.viewportText(), "")
    }

    #if !(targetEnvironment(simulator) && arch(x86_64))
    func testRealEngineIsSupportedWhereLibghosttyLinks() {
        XCTAssertTrue(KoreVTEngine.isSupported)
    }
    #endif
}
