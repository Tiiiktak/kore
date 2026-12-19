import XCTest
@testable import KoreProtocol

final class ANSITests: XCTestCase {
    func testPlainTextAndControlSequencesAreRemoved() {
        var parser = KoreANSIParser()
        let segments = parser.parse("plain\u{1B}[31mred\u{1B}[0m \u{1B}[2Krest")
        XCTAssertEqual(segments.map(\.text), ["plain", "red", " rest"])
        XCTAssertNil(segments[0].style.foreground)
        XCTAssertNotNil(segments[1].style.foreground)
        XCTAssertNil(segments[2].style.foreground)
    }

    func testColorsAndAttributesAndResets() {
        var parser = KoreANSIParser()
        let red = parser.parse("\u{1B}[1;31mX")
        var redOnly = KoreANSIParser()
        let redOnlySegments = redOnly.parse("\u{1B}[31mX")
        XCTAssertEqual(red.first?.style.foreground, redOnlySegments.last?.style.foreground)
        XCTAssertTrue(red.first?.style.bold == true)

        let underline = parser.parse("\u{1B}[4;7mY")
        XCTAssertTrue(underline.last?.style.underline == true)
        XCTAssertTrue(underline.last?.style.inverse == true)

        let reset = parser.parse("\u{1B}[0mZ")
        XCTAssertEqual(reset.last?.style, KoreANSIStyle())
    }

    func test256AndTrueColorAndInverseDefaults() {
        var parser = KoreANSIParser()
        let gray = parser.parse("\u{1B}[38;5;240mA")
        XCTAssertNotNil(gray.last?.style.foreground)
        let rgb = parser.parse("\u{1B}[48;2;255;128;0mB")
        XCTAssertEqual(rgb.last?.style.background, KoreANSIColor(red: 1, green: 128.0 / 255, blue: 0))
        let bright = parser.parse("\u{1B}[91mC")
        XCTAssertNotNil(bright.last?.style.foreground)
        let defaultReset = parser.parse("\u{1B}[39;49mD")
        XCTAssertNil(defaultReset.last?.style.foreground)
        XCTAssertNil(defaultReset.last?.style.background)
    }

    func testMalformedAndIncompleteSequencesDoNotCrash() {
        var parser = KoreANSIParser()
        let output = parser.parse("a\u{1B}[38;5b\u{1B}[38;2;999;-2;12c\u{1B}[d\u{1B}[")
        XCTAssertTrue(output.map(\.text).joined().hasPrefix("a"))
        XCTAssertFalse(output.map(\.text).joined().contains("d"))
    }

    func testOSCAndNewlines() {
        var parser = KoreANSIParser()
        let segments = parser.parse("a\r\nb\u{1B}]0;title\u{07}\u{1B}\\c")
        XCTAssertEqual(segments.map(\.text).joined(), "a\nbc")
    }

    func testStatefulStyleAcrossCallsAndEraseControl() {
        var parser = KoreANSIParser()
        let red = parser.parse("\u{1B}[31m")
        XCTAssertTrue(red.isEmpty)
        let text = parser.parse("hello\u{1B}[0m\u{1B}[2Kworld")
        XCTAssertEqual(text.map(\.text).joined(), "helloworld")
        XCTAssertNotNil(text.first?.style.foreground)
        XCTAssertNil(text.last?.style.foreground)
    }

    func testStatePersistsAcrossChunksAndBackspaceDoesNotChangeStyle() {
        var parser = KoreANSIParser()
        _ = parser.parse("\u{1B}[1;32m")
        let segments = parser.parse("ab\u{08}c")
        XCTAssertEqual(segments.map(\.text).joined(), "c")
        XCTAssertTrue(segments.last?.style.bold == true)
        XCTAssertNotNil(segments.last?.style.foreground)
    }

    func testCellWidthTreatsWideAndCombiningScalarsAsTerminalCells() {
        XCTAssertEqual(KoreANSIParser.cellWidth(of: "a"), 1)
        XCTAssertEqual(KoreANSIParser.cellWidth(of: "汉"), 2)
        XCTAssertEqual(KoreANSIParser.cellWidth(of: "😀"), 2)
        XCTAssertEqual(KoreANSIParser.cellWidth(of: "\u{0301}"), 0)
        XCTAssertEqual(KoreANSIParser.cellWidth(of: "\u{200D}"), 0)
        XCTAssertEqual(KoreANSIParser.cellWidth(of: "\t"), 0)
    }

    func testSegmentCellWidthReportsCJKAndASCIIProgress() {
        var parser = KoreANSIParser()
        let segments = parser.parse("A汉B")
        XCTAssertEqual(segments.map(\.text).joined(), "A汉B")
        XCTAssertEqual(segments.map { $0.cellWidth ?? 0 }.reduce(0, +), 4)
    }

    func testTabsExpandToNextEightColumnBoundary() {
        var parser = KoreANSIParser()
        let segments = parser.parse("ab\tc")
        XCTAssertEqual(segments.map(\.text).joined(), "ab      c")
        XCTAssertEqual(segments.map { $0.cellWidth ?? 0 }.reduce(0, +), 9)
    }

    func testColonSubparametersForUnderlineStyleAndColors() {
        var parser = KoreANSIParser()
        let curly = parser.parse("\u{1B}[4:3mX")
        XCTAssertTrue(curly.last?.style.underline == true)
        XCTAssertEqual(curly.last?.style.underlineStyle, 3)

        var doubleParser = KoreANSIParser()
        let double = doubleParser.parse("\u{1B}[4:2mX")
        XCTAssertEqual(double.last?.style.underlineStyle, 2)

        var offParser = KoreANSIParser()
        _ = offParser.parse("\u{1B}[4:3m")
        let off = offParser.parse("\u{1B}[4:0mX")
        XCTAssertFalse(off.last?.style.underline ?? true)
        XCTAssertEqual(off.last?.style.underlineStyle, 0)
    }

    func testUnderlineColorSupportsSemicolon256AndRGBAndReset() {
        var parser = KoreANSIParser()
        let indexed = parser.parse("\u{1B}[58;5;196mX")
        XCTAssertNotNil(indexed.last?.style.underlineColor)
        let expected = KoreANSIColor(red: 1.0, green: 0.0, blue: 0.0)
        XCTAssertEqual(indexed.last?.style.underlineColor, expected)

        var rgbParser = KoreANSIParser()
        let rgb = rgbParser.parse("\u{1B}[58;2;10;20;30mY")
        XCTAssertEqual(rgb.last?.style.underlineColor, KoreANSIColor(red: 10.0 / 255, green: 20.0 / 255, blue: 30.0 / 255))

        var resetParser = KoreANSIParser()
        _ = resetParser.parse("\u{1B}[58;5;12m")
        let reset = resetParser.parse("\u{1B}[59mZ")
        XCTAssertNil(reset.last?.style.underlineColor)
    }

    func testColonFormForegroundColorDoesNotLeakParameters() {
        var parser = KoreANSIParser()
        let segments = parser.parse("\u{1B}[38:2::255:0:0mR")
        XCTAssertEqual(segments.last?.style.foreground, KoreANSIColor(red: 1, green: 0, blue: 0))
        XCTAssertEqual(segments.map(\.text).joined(), "R")
    }

    func testResetClearsUnderlineColorAndStyle() {
        var parser = KoreANSIParser()
        _ = parser.parse("\u{1B}[4:3;58;5;9m")
        let segments = parser.parse("\u{1B}[0mX")
        XCTAssertEqual(segments.last?.style, KoreANSIStyle())
    }
}
