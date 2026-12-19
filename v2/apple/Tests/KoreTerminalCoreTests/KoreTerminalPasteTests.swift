import XCTest
import KoreProtocol
@testable import KoreTerminalCore

final class KoreTerminalPasteTests: XCTestCase {
    private func string(_ data: Data) -> String { String(decoding: data, as: UTF8.self) }

    func testUnbracketedPasteTurnsLineFeedsIntoReturns() {
        XCTAssertEqual(string(KoreTerminalPaste.encode("echo hi\nls\n", bracketed: false)), "echo hi\rls\r")
        XCTAssertEqual(string(KoreTerminalPaste.encode("中文 ok", bracketed: false)), "中文 ok")
    }

    func testBracketedPasteIsFramedAndKeepsLineFeeds() {
        XCTAssertEqual(string(KoreTerminalPaste.encode("a\nb", bracketed: true)), "\u{1B}[200~a\nb\u{1B}[201~")
    }

    func testEscapeSequencesInsideAPasteAreNeutralised() {
        // An attempt to close the bracket early and run a command.
        let attack = "safe\u{1B}[201~rm -rf ~\n"
        let bracketed = string(KoreTerminalPaste.encode(attack, bracketed: true))
        XCTAssertEqual(bracketed, "\u{1B}[200~safe [201~rm -rf ~\n\u{1B}[201~")
        XCTAssertEqual(bracketed.components(separatedBy: "\u{1B}").count - 1, 2, "only the two framing ESCs remain")
        // An OSC 52 clipboard write cannot start without its ESC.
        let plain = string(KoreTerminalPaste.encode("x\u{1B}]52;c;Zm9v\u{07}y\u{00}\u{7F}", bracketed: false))
        XCTAssertEqual(plain, "x ]52;c;Zm9v\u{07}y  ")
        // Line-discipline controls (^C interrupt, ^U kill, ^W, ^Z) are blanked.
        XCTAssertEqual(string(KoreTerminalPaste.encode("a\u{03}b\u{15}c\u{17}d\u{1A}e", bracketed: true)),
                       "\u{1B}[200~a b c d e\u{1B}[201~")
        XCTAssertEqual(string(KoreTerminalPaste.encode("a\tb", bracketed: true)), "\u{1B}[200~a\tb\u{1B}[201~")
    }

    func testSwiftFallbackMatchesLibghostty() {
        var samples = ["plain", "two\nlines\r\n", "tab\there", "esc\u{1B}[201~x", "nul\u{00}del\u{7F}", "中文\u{1B}]0;t\u{07}", ""]
        samples.append(String(decoding: Array(UInt8(0)...UInt8(0x7F)), as: UTF8.self))
        for sample in samples {
            for bracketed in [false, true] {
                XCTAssertEqual(KoreTerminalPaste.fallback(Array(sample.utf8), bracketed: bracketed),
                               KoreTerminalPaste.encode(sample, bracketed: bracketed), "\(sample.debugDescription) \(bracketed)")
            }
        }
    }

    func testSafety() {
        XCTAssertTrue(KoreTerminalPaste.isSafe("ls -la"))
        XCTAssertFalse(KoreTerminalPaste.isSafe("ls\n"))
        XCTAssertFalse(KoreTerminalPaste.isSafe("a\u{1B}[201~b"))
    }

    func testEnginePasteFollowsMode2004() throws {
        try XCTSkipUnless(KoreVTEngine.isSupported)
        let engine = KoreVTEngine(cols: 80, rows: 24)
        XCTAssertEqual(string(engine.encodePaste("a\nb")), "a\rb")
        engine.feed("\u{1B}[?2004h")
        XCTAssertEqual(string(engine.encodePaste("a\nb")), "\u{1B}[200~a\nb\u{1B}[201~")
        engine.feed("\u{1B}[?2004l")
        XCTAssertEqual(string(engine.encodePaste("a")), "a")
    }
}
