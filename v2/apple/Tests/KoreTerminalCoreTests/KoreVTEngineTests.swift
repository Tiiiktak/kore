// These tests exercise libghostty-vt. On the x86_64 iOS simulator, which
// has no libghostty-vt slice, KoreVTEngine is KoreVTUnavailableEngine and
// KoreVTEngineInterfaceTests covers it instead.
#if !(targetEnvironment(simulator) && arch(x86_64))
import XCTest
import KoreProtocol
@testable import KoreTerminalCore

final class KoreVTEngineTests: XCTestCase {
    private let esc = "\u{1B}"

    private func rowText(_ grid: KoreTerminalGrid, _ row: Int) -> String {
        rowText(Array(grid.row(row)))
    }

    private func rowText(_ cells: [KoreCell]) -> String {
        var text = cells.filter { $0.width > 0 }.map(\.text).joined()
        while text.hasSuffix(" ") { text.removeLast() }
        return text
    }

    private func rgb(_ r: Int, _ g: Int, _ b: Int) -> KoreANSIColor {
        KoreANSIColor(red: Double(r) / 255, green: Double(g) / 255, blue: Double(b) / 255)
    }

    /// The theme color after the 8-bit round trip through libghostty.
    private func quantized(_ color: KoreANSIColor) -> KoreANSIColor {
        func q(_ v: Double) -> Double { (v * 255).rounded() / 255 }
        return KoreANSIColor(red: q(color.red), green: q(color.green), blue: q(color.blue))
    }

    func testLibraryVersionIs110() {
        XCTAssertTrue(KoreVTEngine.libraryVersion.hasPrefix("1.1."), KoreVTEngine.libraryVersion)
    }

    func testPlainTextAndCursor() {
        let engine = KoreVTEngine(cols: 20, rows: 4)
        engine.feed("hello\r\nworld")
        let grid = engine.snapshotGrid()

        XCTAssertEqual(grid.cols, 20)
        XCTAssertEqual(grid.rows, 4)
        XCTAssertEqual(grid.cells.count, 80)
        XCTAssertEqual(rowText(grid, 0), "hello")
        XCTAssertEqual(rowText(grid, 1), "world")
        XCTAssertEqual(rowText(grid, 2), "")
        XCTAssertEqual(grid[0, 0], KoreCell(text: "h"))
        XCTAssertEqual(grid[0, 5], KoreCell.blank)
        XCTAssertEqual(grid.cursor.row, 1)
        XCTAssertEqual(grid.cursor.col, 5)
        XCTAssertTrue(grid.cursor.visible)
        XCTAssertEqual(grid.cursor.shape, .block)
        XCTAssertFalse(grid.isAlternateScreen)
        XCTAssertEqual(grid.defaultForeground, quantized(KoreVTTheme.kore.foreground))
        XCTAssertEqual(grid.defaultBackground, quantized(KoreVTTheme.kore.background))
        XCTAssertNotEqual(grid.modeBits & KoreTerminalMode.cursorVisible, 0)
        XCTAssertNotEqual(grid.modeBits & KoreTerminalMode.autoWrap, 0)
        XCTAssertEqual(engine.viewportText(), "hello\nworld")
    }

    func testFeedAcceptsDataAndBytes() {
        let engine = KoreVTEngine(cols: 10, rows: 2)
        engine.feed(Data("ab".utf8))
        engine.feed(Array("cd".utf8))
        // A UTF-8 sequence split across two feeds must still decode.
        let bytes = Array("é".utf8)
        engine.feed([bytes[0]])
        engine.feed([bytes[1]])
        XCTAssertEqual(rowText(engine.snapshotGrid(), 0), "abcdé")
    }

    func testSGRColorsAndAttributes() {
        let engine = KoreVTEngine(cols: 40, rows: 2)
        engine.feed("\(esc)[31mR\(esc)[0m")
        engine.feed("\(esc)[38;5;196mP\(esc)[0m")
        engine.feed("\(esc)[38;2;10;20;30;48;2;200;100;50mT\(esc)[0m")
        engine.feed("\(esc)[1;3;7;9mS\(esc)[0m")
        engine.feed("\(esc)[4:3;58:2::1:2:3mU\(esc)[0m")
        engine.feed("\(esc)[2;5;53mD\(esc)[0m")
        engine.feed("\(esc)[42m \(esc)[0m")
        let grid = engine.snapshotGrid()

        let red = grid[0, 0].style
        XCTAssertEqual(red.foreground, quantized(KoreVTTheme.kore.palette[1]))
        XCTAssertNil(red.background)

        // Index 196 is outside the theme overrides, so it is the xterm cube.
        XCTAssertEqual(grid[0, 1].style.foreground, rgb(255, 0, 0))

        let truecolor = grid[0, 2].style
        XCTAssertEqual(truecolor.foreground, rgb(10, 20, 30))
        XCTAssertEqual(truecolor.background, rgb(200, 100, 50))

        let styled = grid[0, 3].style
        XCTAssertTrue(styled.bold)
        XCTAssertTrue(styled.italic)
        XCTAssertTrue(styled.inverse)
        XCTAssertTrue(styled.strikethrough)
        XCTAssertFalse(styled.underline)

        let underline = grid[0, 4].style
        XCTAssertTrue(underline.underline)
        XCTAssertEqual(underline.underlineStyle, 3)
        XCTAssertEqual(underline.underlineColor, rgb(1, 2, 3))

        let dim = grid[0, 5].style
        XCTAssertTrue(dim.dim)
        XCTAssertTrue(dim.blink)
        XCTAssertTrue(dim.overline)

        XCTAssertEqual(grid[0, 6].style.background, quantized(KoreVTTheme.kore.palette[2]))
        XCTAssertEqual(grid[0, 7].style, KoreANSIStyle())
    }

    func testErasedCellsKeepBackgroundColor() {
        let engine = KoreVTEngine(cols: 10, rows: 2)
        // EL with a non-default background paints bg-only cells.
        engine.feed("\(esc)[44m\(esc)[K\(esc)[0m")
        let grid = engine.snapshotGrid()
        XCTAssertEqual(grid[0, 9].style.background, quantized(KoreVTTheme.kore.palette[4]))
        XCTAssertEqual(grid[0, 9].text, " ")
    }

    func testInvisibleTextIsHidden() {
        let engine = KoreVTEngine(cols: 10, rows: 1)
        engine.feed("\(esc)[8;4mX\(esc)[0m")
        let cell = engine.snapshotGrid()[0, 0]
        XCTAssertEqual(cell.text, " ")
        XCTAssertFalse(cell.style.underline)
    }

    func testWideCJKEmojiAndGraphemeClusters() {
        let engine = KoreVTEngine(cols: 20, rows: 2)
        engine.feed("中a👍e\u{301}|")
        let grid = engine.snapshotGrid()

        XCTAssertEqual(grid[0, 0], KoreCell(text: "中", width: 2))
        XCTAssertEqual(grid[0, 1].width, 0)
        XCTAssertEqual(grid[0, 1].text, "")
        XCTAssertEqual(grid[0, 2], KoreCell(text: "a"))
        XCTAssertEqual(grid[0, 3], KoreCell(text: "👍", width: 2))
        XCTAssertEqual(grid[0, 4].width, 0)
        XCTAssertEqual(grid[0, 5].text, "e\u{301}")
        XCTAssertEqual(grid[0, 5].width, 1)
        XCTAssertEqual(grid[0, 6].text, "|")
        XCTAssertEqual(grid.cursor.col, 7)
        XCTAssertEqual(rowText(grid, 0), "中a👍e\u{301}|")
    }

    func testZWJSequencesFollowGraphemeClusterMode() {
        // Mode 2027 is off by default (as in the daemon's engine), so a ZWJ
        // family takes one wide cell per person.
        let legacy = KoreVTEngine(cols: 20, rows: 1)
        legacy.feed("👨‍👩‍👧|")
        var grid = legacy.snapshotGrid()
        XCTAssertEqual(grid[0, 0].text, "👨‍")
        XCTAssertEqual(grid[0, 0].width, 2)
        XCTAssertEqual(grid[0, 2].text, "👩‍")
        XCTAssertEqual(grid[0, 4].text, "👧")
        XCTAssertEqual(grid[0, 6].text, "|")

        let clustered = KoreVTEngine(cols: 20, rows: 1)
        clustered.feed("\u{1B}[?2027h👨‍👩‍👧|")
        grid = clustered.snapshotGrid()
        XCTAssertEqual(grid[0, 0].text, "👨‍👩‍👧")
        XCTAssertEqual(grid[0, 0].width, 2)
        XCTAssertEqual(grid[0, 1].width, 0)
        XCTAssertEqual(grid[0, 2].text, "|")
    }

    func testWideCharacterWrapsInsteadOfSplitting() {
        let engine = KoreVTEngine(cols: 5, rows: 2)
        engine.feed("abcd中")
        let grid = engine.snapshotGrid()
        XCTAssertEqual(rowText(grid, 0), "abcd")
        XCTAssertEqual(grid[0, 4].width, 1)
        XCTAssertEqual(grid[1, 0], KoreCell(text: "中", width: 2))
    }

    func testCursorMovementShapeAndVisibility() {
        let engine = KoreVTEngine(cols: 20, rows: 6)
        engine.feed("\(esc)[3;5HX")
        var grid = engine.snapshotGrid()
        XCTAssertEqual(grid[2, 4].text, "X")
        XCTAssertEqual(grid.cursor.row, 2)
        XCTAssertEqual(grid.cursor.col, 5)

        engine.feed("\(esc)[2A\(esc)[3C\(esc)[1BY")
        grid = engine.snapshotGrid()
        XCTAssertEqual(grid[1, 8].text, "Y")
        XCTAssertEqual(engine.cursorPosition, KoreVTPoint(row: 1, col: 9))

        engine.feed("\r\(esc)[K\(esc)[10GZ")
        grid = engine.snapshotGrid()
        XCTAssertEqual(rowText(grid, 1), "         Z")

        engine.feed("\(esc)[5 q")
        grid = engine.snapshotGrid()
        XCTAssertEqual(grid.cursor.shape, .bar)
        XCTAssertTrue(grid.cursor.blinking)

        engine.feed("\(esc)[4 q")
        XCTAssertEqual(engine.snapshotGrid().cursor.shape, .underline)

        engine.feed("\(esc)[?25l")
        grid = engine.snapshotGrid()
        XCTAssertFalse(grid.cursor.visible)
        XCTAssertEqual(grid.modeBits & KoreTerminalMode.cursorVisible, 0)
    }

    func testCursorOnWideTailReportsHead() {
        let engine = KoreVTEngine(cols: 10, rows: 2)
        engine.feed("中\(esc)[2G")
        let cursor = engine.snapshotGrid().cursor
        XCTAssertEqual(cursor.col, 0)
        XCTAssertEqual(engine.cursorPosition.col, 1)
    }

    func testAlternateScreenEnterAndExit() {
        let engine = KoreVTEngine(cols: 20, rows: 4)
        engine.feed("primary\r\nshell$ ")
        XCTAssertFalse(engine.snapshotGrid().isAlternateScreen)

        engine.feed("\(esc)[?1049h\(esc)[Halt screen")
        var grid = engine.snapshotGrid()
        XCTAssertTrue(grid.isAlternateScreen)
        XCTAssertNotEqual(grid.modeBits & KoreTerminalMode.altScreen, 0)
        XCTAssertEqual(rowText(grid, 0), "alt screen")
        XCTAssertEqual(rowText(grid, 1), "")
        XCTAssertEqual(engine.scrollbackRowCount, 0)

        engine.feed("\(esc)[?1049l")
        grid = engine.snapshotGrid()
        XCTAssertFalse(grid.isAlternateScreen)
        XCTAssertEqual(grid.modeBits & KoreTerminalMode.altScreen, 0)
        XCTAssertEqual(rowText(grid, 0), "primary")
        XCTAssertEqual(rowText(grid, 1), "shell$")
        XCTAssertEqual(grid.cursor.row, 1)
        XCTAssertEqual(grid.cursor.col, 7)
    }

    func testResizeReflowsPrimaryScreen() {
        let engine = KoreVTEngine(cols: 10, rows: 4)
        engine.feed("0123456789abcde")
        var grid = engine.snapshotGrid()
        XCTAssertEqual(rowText(grid, 0), "0123456789")
        XCTAssertEqual(rowText(grid, 1), "abcde")

        engine.resize(cols: 20, rows: 3)
        grid = engine.snapshotGrid()
        XCTAssertEqual(grid.cols, 20)
        XCTAssertEqual(grid.rows, 3)
        XCTAssertEqual(grid.cells.count, 60)
        XCTAssertNil(grid.dirtyRows)
        XCTAssertEqual(rowText(grid, 0), "0123456789abcde")
        XCTAssertEqual(rowText(grid, 1), "")
        XCTAssertEqual(grid.cursor.row, 0)
        XCTAssertEqual(grid.cursor.col, 15)

        // Shrinking reflows into three rows; the cursor's pending wrap pushes
        // the first one into scrollback, so check the whole screen.
        engine.resize(cols: 5, rows: 3)
        grid = engine.snapshotGrid()
        XCTAssertEqual(rowText(grid, 1), "abcde")
        let last = KoreVTPoint(row: engine.scrollbackRowCount + 2, col: 4)
        XCTAssertEqual(engine.text(from: KoreVTPoint(row: 0, col: 0), to: last, in: .screen), "0123456789abcde")
        XCTAssertEqual(engine.text(from: KoreVTPoint(row: 0, col: 0), to: last, in: .screen, unwrap: false), "01234\n56789\nabcde")
    }

    func testTitleAndWorkingDirectory() {
        let engine = KoreVTEngine(cols: 20, rows: 2)
        engine.feed("\(esc)]2;build — kore\u{07}")
        XCTAssertEqual(engine.title, "build — kore")
        engine.feed("\(esc)]0;both\(esc)\\")
        XCTAssertEqual(engine.title, "both")

        engine.feed("\(esc)]7;file://host/tmp/my%20proj\(esc)\\")
        let grid = engine.snapshotGrid()
        XCTAssertEqual(grid.title, "both")
        XCTAssertEqual(grid.cwd, "/tmp/my proj")
        XCTAssertEqual(rowText(grid, 0), "")

        engine.reset()
        XCTAssertEqual(engine.title, "")
        XCTAssertEqual(engine.cwd, "")
    }

    func testHyperlinks() {
        let engine = KoreVTEngine(cols: 20, rows: 2)
        engine.feed("\(esc)]8;;https://example.com/a\(esc)\\link\(esc)]8;;\(esc)\\ plain")
        let grid = engine.snapshotGrid()
        XCTAssertEqual(grid[0, 0].hyperlink, "https://example.com/a")
        XCTAssertEqual(grid[0, 3].hyperlink, "https://example.com/a")
        XCTAssertNil(grid[0, 4].hyperlink)
        XCTAssertNil(grid[0, 5].hyperlink)
        XCTAssertEqual(rowText(grid, 0), "link plain")
    }

    func testModeBitsFollowTheStream() {
        let engine = KoreVTEngine(cols: 10, rows: 2)
        engine.feed("\(esc)[?2004h\(esc)[?1h\(esc)[?1004h\(esc)[?1000h\(esc)[?1006h\(esc)[>1u")
        let bits = engine.modeBits
        XCTAssertNotEqual(bits & KoreTerminalMode.bracketedPaste, 0)
        XCTAssertNotEqual(bits & KoreTerminalMode.appCursorKeys, 0)
        XCTAssertNotEqual(bits & KoreTerminalMode.focusEvents, 0)
        XCTAssertNotEqual(bits & KoreTerminalMode.mouseAny, 0)
        XCTAssertNotEqual(bits & KoreTerminalMode.mouseSGR, 0)
        XCTAssertNotEqual(bits & KoreTerminalMode.kittyKeyboard, 0)

        engine.feed("\(esc)[?2004l\(esc)[?1l\(esc)[?7l")
        let cleared = engine.modeBits
        XCTAssertEqual(cleared & KoreTerminalMode.bracketedPaste, 0)
        XCTAssertEqual(cleared & KoreTerminalMode.appCursorKeys, 0)
        XCTAssertEqual(cleared & KoreTerminalMode.autoWrap, 0)
    }

    func testDirtyRowsTrackIncrementalChanges() {
        let engine = KoreVTEngine(cols: 10, rows: 5)
        engine.feed("a\r\nb\r\nc")
        XCTAssertNil(engine.snapshotGrid().dirtyRows)

        let clean = engine.snapshotGrid()
        XCTAssertEqual(clean.dirtyRows, IndexSet())
        XCTAssertEqual(rowText(clean, 1), "b")

        engine.feed("\(esc)[4;1Hd")
        let changed = engine.snapshotGrid()
        XCTAssertEqual(rowText(changed, 3), "d")
        XCTAssertEqual(rowText(changed, 0), "a")
        let dirty = try? XCTUnwrap(changed.dirtyRows)
        XCTAssertTrue(dirty?.contains(3) ?? false)
        XCTAssertFalse(dirty?.contains(0) ?? true)
    }

    func testIncrementalGridMatchesFreshCapture() {
        // Captures between writes reuse clean rows; the result must match an
        // engine that captured only once.
        let chunks = [
            "a\r\nb\r\nc\r\nd", "\r\ne\r\nf", "\(esc)[2;3H\(esc)[31mX", "\(esc)[1L", "\(esc)[3;1H\(esc)[2K",
            "\(esc)[?1049hALT", "\(esc)[?1049l", "\(esc)[4;1H\r\nscrolled\r\nmore", "\(esc)[2J",
            "\(esc)[1;1H中文", "\(esc)]11;rgb:10/20/30\(esc)\\", "\(esc)[S", "\(esc)[T",
        ]
        let incremental = KoreVTEngine(cols: 8, rows: 4)
        var partialSeen = false
        for (index, chunk) in chunks.enumerated() {
            incremental.feed(chunk)
            if index == 4 { _ = incremental.historyRows(0..<incremental.scrollbackRowCount) }
            let grid = incremental.snapshotGrid()
            if let dirty = grid.dirtyRows, dirty.count < grid.rows { partialSeen = true }

            let fresh = KoreVTEngine(cols: 8, rows: 4)
            chunks[...index].forEach(fresh.feed)
            let expected = fresh.snapshotGrid()
            XCTAssertEqual(grid.cells, expected.cells, "after chunk \(index)")
            XCTAssertEqual(grid.cursor, expected.cursor, "after chunk \(index)")
            XCTAssertEqual(grid.defaultBackground, expected.defaultBackground, "after chunk \(index)")
        }
        XCTAssertTrue(partialSeen)
    }

    func testScrollbackHistoryRows() {
        let engine = KoreVTEngine(cols: 12, rows: 4, scrollback: 1000)
        engine.feed((0..<30).map { "line \($0)" }.joined(separator: "\r\n"))
        XCTAssertEqual(engine.scrollbackRowCount, 26)

        let history = engine.historyRows(0..<26)
        XCTAssertEqual(history.count, 26)
        XCTAssertEqual(history.map(rowText), (0..<26).map { "line \($0)" })
        XCTAssertEqual(history[0].count, 12)
        XCTAssertEqual(engine.historyRows(24..<99).map(rowText), ["line 24", "line 25"])
        XCTAssertEqual(engine.historyRows(40..<50), [])

        // Reading history must leave the live viewport where it was.
        let grid = engine.snapshotGrid()
        XCTAssertEqual(rowText(grid, 0), "line 26")
        XCTAssertEqual(rowText(grid, 3), "line 29")
        XCTAssertEqual(grid.cursor.row, 3)
        engine.feed("\r\nnext")
        XCTAssertEqual(rowText(engine.snapshotGrid(), 3), "next")
    }

    func testHistoryRowsKeepStyles() {
        let engine = KoreVTEngine(cols: 10, rows: 2)
        engine.feed("\(esc)[38;2;1;2;3m中\(esc)[0m\r\n\r\n\r\n")
        let row = engine.historyRows(0..<1).first
        XCTAssertEqual(row?[0].text, "中")
        XCTAssertEqual(row?[0].width, 2)
        XCTAssertEqual(row?[1].width, 0)
        XCTAssertEqual(row?[0].style.foreground, rgb(1, 2, 3))
    }

    func testSelectionTextExtraction() {
        let engine = KoreVTEngine(cols: 10, rows: 3)
        engine.feed("first line\r\nsecond\r\nthird")
        XCTAssertEqual(engine.text(from: KoreVTPoint(row: 0, col: 6), to: KoreVTPoint(row: 1, col: 2), in: .viewport), "line\nsec")
        XCTAssertEqual(engine.text(from: KoreVTPoint(row: 1, col: 0), to: KoreVTPoint(row: 2, col: 9), in: .screen), "second\nthird")
        XCTAssertEqual(engine.text(from: KoreVTPoint(row: 0, col: 1), to: KoreVTPoint(row: 2, col: 3), in: .viewport, rectangle: true), "irs\neco\nhir")
        XCTAssertNil(engine.text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: 9, col: 0), in: .viewport))

        let wrapped = KoreVTEngine(cols: 5, rows: 3)
        wrapped.feed("abcdefgh")
        XCTAssertEqual(wrapped.text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: 1, col: 4), in: .viewport), "abcdefgh")
        XCTAssertEqual(wrapped.text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: 1, col: 4), in: .viewport, unwrap: false), "abcde\nfgh")
    }

    // MARK: - Daemon snapshot seeding

    private func snapshot(_ fields: [String: Any]) throws -> ViewportSnapshot {
        var json: [String: Any] = [
            "size": ["cols": 20, "rows": 4, "pixel_w": 160, "pixel_h": 64],
            "cursor": ["x": 0, "y": 0, "visible": true, "style": 0],
            "mode_bits": 0,
            "seq": 42,
            "scrollback_lines": 0,
            "viewport_ansi": "",
        ]
        json.merge(fields) { $1 }
        let data = try JSONSerialization.data(withJSONObject: json)
        return try JSONDecoder().decode(ViewportSnapshot.self, from: data)
    }

    func testSeedFromSnapshotThenApplyTermData() throws {
        let snap = try snapshot([
            "cursor": ["x": 7, "y": 1, "visible": true, "style": 0],
            "mode_bits": KoreTerminalMode.bracketedPaste | KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap,
            "title": "claude — kore",
            "cwd": "/tmp/proj",
            "viewport_ansi": "\(esc)[1;32mok\(esc)[0m done\r\nshell$",
        ])
        let engine = KoreVTEngine(cols: 80, rows: 24)
        engine.feed("stale content that must disappear")
        engine.apply(snap)

        var grid = engine.snapshotGrid()
        XCTAssertEqual(grid.cols, 20)
        XCTAssertEqual(grid.rows, 4)
        XCTAssertEqual(rowText(grid, 0), "ok done")
        XCTAssertEqual(rowText(grid, 1), "shell$")
        XCTAssertTrue(grid[0, 0].style.bold)
        XCTAssertEqual(grid[0, 0].style.foreground, quantized(KoreVTTheme.kore.palette[2]))
        XCTAssertEqual(grid[0, 2].style, KoreANSIStyle())
        XCTAssertEqual(grid.cursor.row, 1)
        XCTAssertEqual(grid.cursor.col, 7)
        XCTAssertEqual(grid.title, "claude — kore")
        XCTAssertEqual(grid.cwd, "/tmp/proj")
        XCTAssertEqual(grid.modeBits & ~KoreTerminalMode.canonicalEcho, snap.modeBits)

        // TERM_DATA continues from the snapshot's cursor.
        engine.feed("ls\r\nfile.txt\r\nshell$ ")
        grid = engine.snapshotGrid()
        XCTAssertEqual(rowText(grid, 1), "shell$ ls")
        XCTAssertEqual(rowText(grid, 2), "file.txt")
        XCTAssertEqual(rowText(grid, 3), "shell$")
        XCTAssertEqual(grid.cursor.col, 7)
    }

    func testSeedFromAlternateScreenSnapshot() throws {
        let snap = try snapshot([
            "cursor": ["x": 2, "y": 3, "visible": false, "style": 2],
            "mode_bits": KoreTerminalMode.altScreen | KoreTerminalMode.appCursorKeys | KoreTerminalMode.mouseAny | KoreTerminalMode.mouseSGR,
            "viewport_ansi": "  vim\r\n~\r\n~",
        ])
        let engine = KoreVTEngine(snapshot: snap)
        var grid = engine.snapshotGrid()
        XCTAssertTrue(grid.isAlternateScreen)
        XCTAssertEqual(rowText(grid, 0), "  vim")
        XCTAssertEqual(rowText(grid, 2), "~")
        XCTAssertFalse(grid.cursor.visible)
        XCTAssertEqual(grid.cursor.row, 3)
        XCTAssertEqual(grid.cursor.col, 2)
        XCTAssertEqual(grid.cursor.shape, .block)
        XCTAssertFalse(grid.cursor.blinking)
        XCTAssertNotEqual(grid.modeBits & KoreTerminalMode.appCursorKeys, 0)
        XCTAssertNotEqual(grid.modeBits & KoreTerminalMode.mouseAny, 0)
        XCTAssertNotEqual(grid.modeBits & KoreTerminalMode.mouseSGR, 0)

        // The program leaving the alternate screen returns to a blank primary.
        engine.feed("\(esc)[?1049l")
        grid = engine.snapshotGrid()
        XCTAssertFalse(grid.isAlternateScreen)
        XCTAssertEqual(rowText(grid, 0), "")
    }

    func testSeedWithScrollbackFillsHistory() throws {
        let history = (0..<6).map { "old \($0)" }.joined(separator: "\r\n")
        let snap = try snapshot([
            "cursor": ["x": 3, "y": 1, "visible": true, "style": 0],
            "scrollback_lines": 6,
            "scrollback_ansi": history,
            "viewport_ansi": "top\r\nnow",
        ])
        let engine = KoreVTEngine(snapshot: snap)
        let grid = engine.snapshotGrid()
        XCTAssertEqual(rowText(grid, 0), "top")
        XCTAssertEqual(rowText(grid, 1), "now")
        XCTAssertEqual(grid.cursor.row, 1)
        XCTAssertEqual(engine.scrollbackRowCount, 6)
        XCTAssertEqual(engine.historyRows(0..<6).map(rowText), (0..<6).map { "old \($0)" })
    }

    func testSeedDoesNotLeakHistoryPenIntoEmptyViewport() throws {
        // The last history line leaves a blue background pen set and the
        // viewport is empty (the user just ran `clear`). Neither the line
        // feeds that push history off the screen nor later output may pick
        // up that background.
        let snap = try snapshot([
            "size": ["cols": 10, "rows": 3],
            "cursor": ["x": 0, "y": 0, "visible": true, "style": 0],
            "scrollback_lines": 2,
            "scrollback_ansi": "plain\r\n\(esc)[44mblue",
            "viewport_ansi": "",
        ])
        let engine = KoreVTEngine(snapshot: snap)
        XCTAssertEqual(engine.scrollbackRowCount, 2)
        var grid = engine.snapshotGrid()
        for row in 0..<grid.rows {
            for col in 0..<grid.cols {
                XCTAssertNil(grid[row, col].style.background, "cell \(row),\(col)")
            }
        }

        engine.feed("x")
        grid = engine.snapshotGrid()
        XCTAssertEqual(rowText(grid, 0), "x")
        XCTAssertEqual(grid[0, 0].style, KoreANSIStyle())
    }

    func testSeedRestoresKittyKeyboard() throws {
        for screen in [0, KoreTerminalMode.altScreen] {
            let bits = screen | KoreTerminalMode.cursorVisible | KoreTerminalMode.kittyKeyboard
            let engine = KoreVTEngine(snapshot: try snapshot(["mode_bits": bits, "viewport_ansi": "x"]))
            XCTAssertEqual(engine.modeBits, bits, "screen bit \(screen)")
            XCTAssertNotEqual(engine.snapshotGrid().modeBits & KoreTerminalMode.kittyKeyboard, 0)
        }

        // A replay without the bit drops flags pushed before it.
        let engine = KoreVTEngine(cols: 20, rows: 4)
        engine.feed("\(esc)[>1u")
        engine.apply(try snapshot(["mode_bits": KoreTerminalMode.cursorVisible]))
        XCTAssertEqual(engine.modeBits & KoreTerminalMode.kittyKeyboard, 0)
    }

    func testSeedRoundTripsEveryModeBit() throws {
        // Snapshot taken from one engine and applied to another reproduces
        // the same mode bits (canonicalEcho is termios, not VT state).
        let source = KoreVTEngine(cols: 20, rows: 4)
        source.feed("\(esc)[?1049h\(esc)[?2004h\(esc)[?1h\(esc)[?1004h\(esc)[?2026h\(esc)[?1003h\(esc)[?1006h\(esc)[>5u")
        let bits = source.modeBits
        for mode in [KoreTerminalMode.altScreen, KoreTerminalMode.cursorVisible, KoreTerminalMode.mouseAny,
                     KoreTerminalMode.bracketedPaste, KoreTerminalMode.appCursorKeys, KoreTerminalMode.focusEvents,
                     KoreTerminalMode.syncOutput, KoreTerminalMode.mouseSGR, KoreTerminalMode.autoWrap,
                     KoreTerminalMode.kittyKeyboard] {
            XCTAssertNotEqual(bits & mode, 0, "source mode \(mode)")
        }
        let seeded = KoreVTEngine(snapshot: try snapshot(["mode_bits": bits]))
        XCTAssertEqual(seeded.modeBits, bits)
    }

    func testSeedingFromWireFrame() throws {
        let body = Data(#"{"size":{"cols":12,"rows":3},"cursor":{"x":5,"y":0,"visible":true,"style":0},"mode_bits":2,"seq":7,"scrollback_lines":0,"title":"t","viewport_ansi":"hello"}"#.utf8)
        var frame = Data("KORESNP1".utf8)
        frame.append(0)
        var crc = Self.crc32(body).bigEndian
        frame.append(Data(bytes: &crc, count: 4))
        frame.append(body)
        let engine = KoreVTEngine(snapshot: try ViewportSnapshot.decode(frame))
        let grid = engine.snapshotGrid()
        XCTAssertEqual(grid.cols, 12)
        XCTAssertEqual(rowText(grid, 0), "hello")
        XCTAssertEqual(grid.cursor.col, 5)
        XCTAssertEqual(grid.title, "t")
    }

    func testReplaySnapshotResetsPreviousState() throws {
        let engine = KoreVTEngine(cols: 20, rows: 4)
        engine.feed("\(esc)[?1049h\(esc)]2;old\u{07}garbage\(esc)[?2004h")
        engine.apply(try snapshot(["viewport_ansi": "fresh"]))
        let grid = engine.snapshotGrid()
        XCTAssertFalse(grid.isAlternateScreen)
        XCTAssertEqual(grid.title, "")
        XCTAssertEqual(rowText(grid, 0), "fresh")
        XCTAssertEqual(grid.modeBits & KoreTerminalMode.bracketedPaste, 0)
        XCTAssertNil(grid.dirtyRows)
    }

    func testThemeIsInstalledAsTerminalDefault() {
        let theme = KoreVTTheme(foreground: rgb(1, 2, 3), background: rgb(4, 5, 6), palette: [rgb(7, 8, 9)])
        let engine = KoreVTEngine(cols: 4, rows: 1, theme: theme)
        engine.feed("\(esc)[30mx")
        var grid = engine.snapshotGrid()
        XCTAssertEqual(grid.defaultForeground, rgb(1, 2, 3))
        XCTAssertEqual(grid.defaultBackground, rgb(4, 5, 6))
        XCTAssertEqual(grid[0, 0].style.foreground, rgb(7, 8, 9))

        // OSC 11 overrides the background until reset.
        engine.feed("\(esc)]11;rgb:ff/00/00\(esc)\\")
        XCTAssertEqual(engine.snapshotGrid().defaultBackground, rgb(255, 0, 0))
        engine.reset()
        grid = engine.snapshotGrid()
        XCTAssertEqual(grid.defaultBackground, rgb(4, 5, 6))
    }

    func testDecodePwd() {
        XCTAssertEqual(KoreVTEngine.decodePwd("file://host/a%2Fb/c"), "/a/b/c")
        XCTAssertEqual(KoreVTEngine.decodePwd("/plain/path"), "/plain/path")
        XCTAssertEqual(KoreVTEngine.decodePwd("file://host"), "file://host")
    }

    func testFocusReportingMode1004() {
        let engine = KoreVTEngine(cols: 40, rows: 10)
        XCTAssertFalse(engine.focusReportingEnabled)
        engine.feed("\u{1B}[?1004h")
        XCTAssertTrue(engine.focusReportingEnabled)
        engine.feed("\u{1B}[?1004l")
        XCTAssertFalse(engine.focusReportingEnabled)
    }

    func testSearchMatchesAndHyperlinkDetection() throws {
        let state = KoreTerminalPaneRenderState(cols: 60, rows: 6)
        state.apply(try snapshot([
            "size": ["cols": 60, "rows": 6, "pixel_w": 480, "pixel_h": 96],
            "viewport_ansi": "Visit https://kore.example.com/docs today\r\nSecond line with kore match"
        ]))
        _ = state.publish()

        let matches = state.searchMatches(for: "kore", caseSensitive: false)
        XCTAssertEqual(matches.count, 2)
        let highlights = state.visibleFindHighlights(for: matches, currentIndex: 1)
        XCTAssertEqual(highlights.count, 2)
        XCTAssertEqual(highlights.filter(\.isCurrent).count, 1)

        let link = state.hyperlink(at: KoreGridPoint(row: 0, col: 10))
        XCTAssertEqual(link?.url.absoluteString, "https://kore.example.com/docs")
    }

    func testOptionAsAltSettingMapping() {
        XCTAssertEqual(KoreOptionAsAlt.fromSetting("automatic"), .automatic)
        XCTAssertEqual(KoreOptionAsAlt.fromSetting("composes_characters"), .none)
        XCTAssertEqual(KoreOptionAsAlt.fromSetting("sends_alt"), .both)
        XCTAssertEqual(KoreOptionAsAlt.fromSetting("left_sends_alt"), .left)
        XCTAssertEqual(KoreOptionAsAlt.fromSetting("right_sends_alt"), .right)
    }

    private static func crc32(_ data: Data) -> UInt32 {
        var crc: UInt32 = 0xFFFF_FFFF
        for byte in data {
            crc ^= UInt32(byte)
            for _ in 0..<8 { crc = (crc >> 1) ^ (0xEDB8_8320 & (0 &- (crc & 1))) }
        }
        return ~crc
    }
}

#endif
