import XCTest
import KoreProtocol
import KoreTerminalCore

/// Mouse and wheel encoding through libghostty's mouse encoder, driven by
/// modes the program enables in the byte stream.
final class KoreMouseEncoderTests: XCTestCase {
    private let esc: UInt8 = 0x1B
    private let cell = KoreGridPoint(row: 2, col: 4)

    private func makeEngine(_ modes: String = "") -> KoreVTEngine {
        let engine = KoreVTEngine(cols: 80, rows: 24)
        engine.feed(modes)
        return engine
    }

    private func x10(_ button: UInt8, col: Int, row: Int) -> Data {
        Data([esc, 0x5B, 0x4D, 32 + button, UInt8(32 + col + 1), UInt8(32 + row + 1)])
    }

    private func text(_ string: String) -> Data { Data(string.utf8) }

    // MARK: - No mode

    func testNothingIsReportedWithoutAMouseMode() {
        let engine = makeEngine()
        XCTAssertFalse(engine.reportsMouse)
        XCTAssertEqual(engine.encodeMouse(.press, button: .left, cell: cell, modifiers: [], buttonsHeld: false), Data())
        XCTAssertEqual(engine.encodeMouse(.release, button: .left, cell: cell, modifiers: [], buttonsHeld: false), Data())
        XCTAssertEqual(engine.encodeMouse(.motion, button: nil, cell: cell, modifiers: [], buttonsHeld: false), Data())
        XCTAssertNil(engine.encodeWheel(lines: 3, cell: cell, modifiers: []))
    }

    func testReportsMouseFollowsEachTrackingMode() {
        for mode in [9, 1000, 1002, 1003] {
            let engine = makeEngine("\u{1B}[?\(mode)h")
            XCTAssertTrue(engine.reportsMouse, "mode \(mode)")
            engine.feed("\u{1B}[?\(mode)l")
            XCTAssertFalse(engine.reportsMouse, "mode \(mode) off")
        }
        // A format mode alone does not turn reporting on.
        XCTAssertFalse(makeEngine("\u{1B}[?1006h").reportsMouse)
    }

    // MARK: - 1000 normal tracking, X10 format

    func testNormalTrackingX10PressAndRelease() {
        let engine = makeEngine("\u{1B}[?1000h")
        XCTAssertEqual(engine.encodeMouse(.press, button: .left, cell: cell, modifiers: [], buttonsHeld: false),
                       x10(0, col: 4, row: 2))
        XCTAssertEqual(engine.encodeMouse(.press, button: .middle, cell: cell, modifiers: [], buttonsHeld: false),
                       x10(1, col: 4, row: 2))
        XCTAssertEqual(engine.encodeMouse(.press, button: .right, cell: cell, modifiers: [], buttonsHeld: false),
                       x10(2, col: 4, row: 2))
        // X10-format releases do not say which button: code 3.
        XCTAssertEqual(engine.encodeMouse(.release, button: .left, cell: cell, modifiers: [], buttonsHeld: false),
                       x10(3, col: 4, row: 2))
    }

    func testNormalTrackingIgnoresMotionAndDrag() {
        let engine = makeEngine("\u{1B}[?1000h")
        _ = engine.encodeMouse(.press, button: .left, cell: cell, modifiers: [], buttonsHeld: false)
        XCTAssertEqual(engine.encodeMouse(.motion, button: .left, cell: KoreGridPoint(row: 2, col: 9),
                                          modifiers: [], buttonsHeld: true), Data())
        XCTAssertEqual(engine.encodeMouse(.motion, button: nil, cell: KoreGridPoint(row: 3, col: 9),
                                          modifiers: [], buttonsHeld: false), Data())
    }

    func testX10ModeReportsPressesOnly() {
        let engine = makeEngine("\u{1B}[?9h")
        XCTAssertEqual(engine.encodeMouse(.press, button: .left, cell: cell, modifiers: [], buttonsHeld: false),
                       x10(0, col: 4, row: 2))
        XCTAssertEqual(engine.encodeMouse(.release, button: .left, cell: cell, modifiers: [], buttonsHeld: false), Data())
    }

    // MARK: - 1002 button tracking

    func testButtonTrackingReportsDragButNotPlainMotion() {
        let engine = makeEngine("\u{1B}[?1002h")
        XCTAssertEqual(engine.encodeMouse(.motion, button: nil, cell: KoreGridPoint(row: 2, col: 6),
                                          modifiers: [], buttonsHeld: false), Data())
        XCTAssertEqual(engine.encodeMouse(.press, button: .left, cell: cell, modifiers: [], buttonsHeld: false),
                       x10(0, col: 4, row: 2))
        // Drag: the held button plus 32.
        XCTAssertEqual(engine.encodeMouse(.motion, button: .left, cell: KoreGridPoint(row: 2, col: 5),
                                          modifiers: [], buttonsHeld: true), x10(32, col: 5, row: 2))
    }

    func testMotionInTheSameCellIsDeduplicated() {
        let engine = makeEngine("\u{1B}[?1002h")
        _ = engine.encodeMouse(.press, button: .left, cell: cell, modifiers: [], buttonsHeld: false)
        let next = KoreGridPoint(row: 2, col: 5)
        XCTAssertEqual(engine.encodeMouse(.motion, button: .left, cell: next, modifiers: [], buttonsHeld: true),
                       x10(32, col: 5, row: 2))
        XCTAssertEqual(engine.encodeMouse(.motion, button: .left, cell: next, modifiers: [], buttonsHeld: true), Data())
        XCTAssertEqual(engine.encodeMouse(.motion, button: .left, cell: KoreGridPoint(row: 2, col: 6),
                                          modifiers: [], buttonsHeld: true), x10(32, col: 6, row: 2))
    }

    // MARK: - 1003 any-event tracking

    func testAnyEventTrackingReportsMotionWithoutAButton() {
        let engine = makeEngine("\u{1B}[?1003h")
        // No button: code 3, plus 32 for motion.
        XCTAssertEqual(engine.encodeMouse(.motion, button: nil, cell: cell, modifiers: [], buttonsHeld: false),
                       x10(35, col: 4, row: 2))
        XCTAssertEqual(engine.encodeMouse(.motion, button: nil, cell: cell, modifiers: [], buttonsHeld: false), Data())
    }

    // MARK: - 1006 SGR format

    func testSGRFormatPressReleaseAndWheel() {
        let engine = makeEngine("\u{1B}[?1000h\u{1B}[?1006h")
        XCTAssertEqual(engine.encodeMouse(.press, button: .left, cell: cell, modifiers: [], buttonsHeld: false),
                       text("\u{1B}[<0;5;3M"))
        // SGR releases keep the button.
        XCTAssertEqual(engine.encodeMouse(.release, button: .left, cell: cell, modifiers: [], buttonsHeld: false),
                       text("\u{1B}[<0;5;3m"))
        XCTAssertEqual(engine.encodeMouse(.release, button: .right, cell: cell, modifiers: [], buttonsHeld: false),
                       text("\u{1B}[<2;5;3m"))
        XCTAssertEqual(engine.encodeMouse(.press, button: .wheelUp, cell: cell, modifiers: [], buttonsHeld: false),
                       text("\u{1B}[<64;5;3M"))
        XCTAssertEqual(engine.encodeMouse(.press, button: .wheelDown, cell: cell, modifiers: [], buttonsHeld: false),
                       text("\u{1B}[<65;5;3M"))
    }

    func testSGRFormatModifiers() {
        let engine = makeEngine("\u{1B}[?1000h\u{1B}[?1006h")
        func press(_ modifiers: KoreMouseModifiers) -> Data {
            engine.encodeMouse(.press, button: .left, cell: cell, modifiers: modifiers, buttonsHeld: false)
        }
        XCTAssertEqual(press(.shift), text("\u{1B}[<4;5;3M"))
        XCTAssertEqual(press(.option), text("\u{1B}[<8;5;3M"))
        XCTAssertEqual(press(.control), text("\u{1B}[<16;5;3M"))
        XCTAssertEqual(press([.shift, .control]), text("\u{1B}[<20;5;3M"))
        // No mouse format encodes command.
        XCTAssertEqual(press(.command), text("\u{1B}[<0;5;3M"))
    }

    // MARK: - Clamping and resize

    func testCellsOutsideTheGridAreClamped() {
        let engine = makeEngine("\u{1B}[?1000h\u{1B}[?1006h")
        XCTAssertEqual(engine.encodeMouse(.press, button: .left, cell: KoreGridPoint(row: 500, col: -3),
                                          modifiers: [], buttonsHeld: false), text("\u{1B}[<0;1;24M"))
        XCTAssertEqual(engine.encodeMouse(.press, button: .left, cell: KoreGridPoint(row: -1, col: 900),
                                          modifiers: [], buttonsHeld: false), text("\u{1B}[<0;80;1M"))
    }

    func testResizeMovesTheClampEdge() {
        let engine = makeEngine("\u{1B}[?1000h\u{1B}[?1006h")
        engine.resize(cols: 100, rows: 40)
        XCTAssertEqual(engine.encodeMouse(.press, button: .left, cell: KoreGridPoint(row: 39, col: 99),
                                          modifiers: [], buttonsHeld: false), text("\u{1B}[<0;100;40M"))
        engine.resize(cols: 10, rows: 5)
        XCTAssertEqual(engine.encodeMouse(.press, button: .left, cell: KoreGridPoint(row: 39, col: 99),
                                          modifiers: [], buttonsHeld: false), text("\u{1B}[<0;10;5M"))
    }

    // MARK: - Wheel

    func testAlternateScreenWheelSendsArrowKeys() {
        let engine = makeEngine("\u{1B}[?1049h")
        XCTAssertFalse(engine.reportsMouse)
        XCTAssertEqual(engine.encodeWheel(lines: 2, cell: cell, modifiers: []), text("\u{1B}[A\u{1B}[A"))
        XCTAssertEqual(engine.encodeWheel(lines: -3, cell: cell, modifiers: []), text("\u{1B}[B\u{1B}[B\u{1B}[B"))
        XCTAssertEqual(engine.encodeWheel(lines: 0, cell: cell, modifiers: []), Data())
    }

    /// libghostty starts with alternate scroll (1007) on, like Ghostty, and
    /// RIS (used by `apply(_:)` before seeding) turns it back on.
    func testAlternateScrollIsOnByDefaultAndAfterReset() {
        let engine = makeEngine("\u{1B}[?1007l")
        engine.reset()
        engine.feed("\u{1B}[?1049h")
        XCTAssertEqual(engine.encodeWheel(lines: 1, cell: cell, modifiers: []), text("\u{1B}[A"))
    }

    func testAlternateScreenWheelHonoursApplicationCursorKeys() {
        let engine = makeEngine("\u{1B}[?1049h\u{1B}[?1h")
        XCTAssertEqual(engine.encodeWheel(lines: 2, cell: cell, modifiers: []), text("\u{1B}OA\u{1B}OA"))
        XCTAssertEqual(engine.encodeWheel(lines: -1, cell: cell, modifiers: []), text("\u{1B}OB"))
    }

    func testAlternateScrollOffLeavesTheWheelToTheCaller() {
        let engine = makeEngine("\u{1B}[?1049h\u{1B}[?1007l")
        XCTAssertNil(engine.encodeWheel(lines: 2, cell: cell, modifiers: []))
        engine.feed("\u{1B}[?1007h")
        XCTAssertEqual(engine.encodeWheel(lines: 1, cell: cell, modifiers: []), text("\u{1B}[A"))
    }

    func testPrimaryScreenWheelIsLeftToTheCaller() {
        let engine = makeEngine("\u{1B}[?1007h")
        XCTAssertNil(engine.encodeWheel(lines: 2, cell: cell, modifiers: []))
        engine.feed("\u{1B}[?1049h\u{1B}[?1049l")
        XCTAssertNil(engine.encodeWheel(lines: -2, cell: cell, modifiers: []))
    }

    func testWheelWithMouseReportingSendsWheelButtons() {
        let engine = makeEngine("\u{1B}[?1049h\u{1B}[?1000h\u{1B}[?1006h")
        XCTAssertEqual(engine.encodeWheel(lines: 2, cell: cell, modifiers: []),
                       text("\u{1B}[<64;5;3M\u{1B}[<64;5;3M"))
        XCTAssertEqual(engine.encodeWheel(lines: -1, cell: KoreGridPoint(row: 99, col: 0), modifiers: .shift),
                       text("\u{1B}[<69;1;24M"))
        // On the primary screen too: reporting wins over view scrolling.
        engine.feed("\u{1B}[?1049l")
        XCTAssertEqual(engine.encodeWheel(lines: 1, cell: cell, modifiers: []), text("\u{1B}[<64;5;3M"))
    }

    func testWheelInX10ModeIsConsumedButNotReported() {
        let engine = makeEngine("\u{1B}[?9h")
        XCTAssertEqual(engine.encodeWheel(lines: 1, cell: cell, modifiers: []), Data())
    }

    // MARK: - Stub

    /// The stub is `KoreVTEngine` only on the x86_64 iOS simulator, but it
    /// compiles everywhere; check it reports nothing.
    func testUnavailableEngineReportsNothing() {
        let stub = KoreVTUnavailableEngine(cols: 80, rows: 24)
        stub.feed("\u{1B}[?1000h\u{1B}[?1049h")
        XCTAssertFalse(stub.reportsMouse)
        XCTAssertEqual(stub.encodeMouse(.press, button: .left, cell: cell, modifiers: [], buttonsHeld: false), Data())
        XCTAssertNil(stub.encodeWheel(lines: 1, cell: cell, modifiers: []))
    }
}
