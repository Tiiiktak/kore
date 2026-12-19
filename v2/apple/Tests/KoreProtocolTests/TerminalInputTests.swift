import Foundation
import XCTest
@testable import KoreProtocol

final class TerminalInputTests: XCTestCase {
    func testCursorAndNavigationKeys() {
        XCTAssertEqual(KoreTerminalInput.key(.arrowUp), Data("\u{1B}[A".utf8))
        XCTAssertEqual(KoreTerminalInput.key(.arrowUp, applicationCursorKeys: true), Data("\u{1B}OA".utf8))
        XCTAssertEqual(KoreTerminalInput.key(.home), Data("\u{1B}[H".utf8))
        XCTAssertEqual(KoreTerminalInput.key(.end), Data("\u{1B}[F".utf8))
        XCTAssertEqual(KoreTerminalInput.key(.pageDown), Data("\u{1B}[6~".utf8))
        XCTAssertEqual(KoreTerminalInput.key(.deleteForward), Data("\u{1B}[3~".utf8))
    }

    func testFunctionAndControlKeys() {
        XCTAssertEqual(KoreTerminalInput.key(.f1), Data("\u{1B}OP".utf8))
        XCTAssertEqual(KoreTerminalInput.key(.f5), Data("\u{1B}[15~".utf8))
        XCTAssertEqual(KoreTerminalInput.key(.f12), Data("\u{1B}[24~".utf8))
        XCTAssertEqual(KoreTerminalInput.key(.escape), Data([0x1B]))
        XCTAssertEqual(KoreTerminalInput.key(.backspace), Data([0x7F]))
        XCTAssertEqual(KoreTerminalInput.key(.character("c"), control: true), Data([3]))
        XCTAssertEqual(KoreTerminalInput.key(.character("ß"), option: true), Data("ß".utf8))
    }

    func testMouseEncoding() {
        XCTAssertEqual(KoreTerminalInput.mouse(button: 0, x: 4, y: 10, pressed: true), Data("\u{1B}[<0;4;10M".utf8))
        XCTAssertEqual(KoreTerminalInput.mouse(button: 0, x: 4, y: 10, pressed: false), Data("\u{1B}[<0;4;10m".utf8))
        XCTAssertEqual(KoreTerminalInput.mouse(button: 64, x: 1, y: 1, pressed: true), Data("\u{1B}[<64;1;1M".utf8))
        XCTAssertEqual(KoreTerminalInput.mouse(button: 0, x: 4, y: 10, pressed: true, sgr: false), Data([0x1B, 0x5B, 0x4D, 32, 36, 42]))
    }

    func testPasteAndFocusEncoding() {
        XCTAssertEqual(KoreTerminalInput.paste("a", bracketed: false), Data("a".utf8))
        XCTAssertEqual(KoreTerminalInput.paste("a", bracketed: true), Data("\u{1B}[200~a\u{1B}[201~".utf8))
        XCTAssertEqual(KoreTerminalInput.paste("a\nb", bracketed: false), Data("a\rb".utf8))
        XCTAssertEqual(KoreTerminalInput.paste("x\u{1B}[201~y", bracketed: true), Data("\u{1B}[200~x [201~y\u{1B}[201~".utf8))
        XCTAssertEqual(KoreTerminalInput.focus(true), Data("\u{1B}[I".utf8))
        XCTAssertEqual(KoreTerminalInput.focus(false), Data("\u{1B}[O".utf8))
    }
}
