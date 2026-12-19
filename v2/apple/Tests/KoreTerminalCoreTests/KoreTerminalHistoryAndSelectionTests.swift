import XCTest
import KoreProtocol
@testable import KoreTerminalCore

/// Monotonic daemon history, engine pruning, and word/line/all selection.
final class KoreTerminalHistoryAndSelectionTests: XCTestCase {
    private func snapshot(_ fields: [String: Any] = [:]) throws -> ViewportSnapshot {
        var json: [String: Any] = [
            "size": ["cols": 20, "rows": 4],
            "cursor": ["x": 0, "y": 0, "visible": true, "style": 0],
            "mode_bits": KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap,
            "seq": 42, "scrollback_lines": 0, "viewport_ansi": "",
        ]
        json.merge(fields) { $1 }
        return try JSONDecoder().decode(ViewportSnapshot.self, from: JSONSerialization.data(withJSONObject: json))
    }

    private func rowText(_ grid: KoreTerminalGrid, _ row: Int) -> String {
        var text = grid.row(row).filter { $0.width > 0 }.map(\.text).joined()
        while text.hasSuffix(" ") { text.removeLast() }
        return text
    }

    private func screenText(_ grid: KoreTerminalGrid) -> [String] {
        (0..<grid.rows).map { rowText(grid, $0) }
    }

    private func pages(_ range: Range<Int>) -> [Int: String] {
        Dictionary(uniqueKeysWithValues: range.map { ($0, "h\($0)") })
    }

    // MARK: Monotonic history

    func testPagesStayAlignedAcrossADaemonTrim() throws {
        let state = KoreTerminalPaneRenderState()
        // Epoch 1: the daemon keeps lines 0..<10; the engine holds none of them.
        state.apply(try snapshot(["scrollback_lines": 10, "scrollback_base_line": 0, "scrollback_epoch": 1,
                                  "viewport_ansi": "live"]))
        XCTAssertEqual(state.historyCutoff, 10)
        state.updateServerHistory(pages(6..<10), baseLine: 0, epoch: 1)
        XCTAssertEqual(state.nextHistoryRequestLine, 6)

        // Reconnect after the daemon trimmed 4 lines and wrote 3 more: the
        // ring now holds 4..<13. Same epoch, so lines keep their numbers and
        // the owner hands the loaded pages back.
        state.resetForGap()
        state.apply(try snapshot(["scrollback_lines": 9, "scrollback_base_line": 4, "scrollback_epoch": 1,
                                  "scrollback_ansi": "h10\r\nh11\r\nh12", "viewport_ansi": "live"]))
        XCTAssertEqual(state.historyCutoff, 10, "base 4 + 9 lines - 3 seeded")
        state.updateServerHistory(pages(6..<10), baseLine: 4, epoch: 1)
        XCTAssertEqual(state.serverFirstLine, 6)
        XCTAssertEqual(state.nextHistoryRequestLine, 6, "lines 4 and 5 can still be requested")

        state.scroll(by: state.maxScrollOffset)
        let top = try XCTUnwrap(state.publish())
        XCTAssertEqual(screenText(top), ["h6", "h7", "h8", "h9"], "the cached pages sit right above the engine")
        state.scroll(by: -4)
        let next = try XCTUnwrap(state.publish())
        XCTAssertEqual(Array(screenText(next).prefix(3)), ["h10", "h11", "h12"], "followed by the seeded lines")

        // The oldest kept line is reached: nothing older is requested.
        state.updateServerHistory(pages(4..<10), baseLine: 4, epoch: 1)
        XCTAssertNil(state.nextHistoryRequestLine)
    }

    func testANewerEpochReplyIsAdopted() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["scrollback_lines": 10, "scrollback_base_line": 0, "scrollback_epoch": 1]))
        state.updateServerHistory(pages(6..<10), baseLine: 0, epoch: 1, totalLines: 10)
        XCTAssertEqual(state.maxScrollOffset, 4)

        // The daemon's reply to a request for epoch 1 carries no lines and
        // its current coordinates: epoch 2, keeping 0..<8.
        state.updateServerHistory([:], baseLine: 0, epoch: 2, totalLines: 8)
        XCTAssertTrue(state.historyAvailable)
        XCTAssertEqual(state.historyEpoch, 2)
        XCTAssertEqual(state.maxScrollOffset, 0, "pages of the old epoch are not shown")
        XCTAssertEqual(state.nextHistoryRequestLine, 8, "paging restarts at the newest line of the new epoch")
        state.updateServerHistory(pages(3..<8), baseLine: 0, epoch: 2, totalLines: 8)
        XCTAssertEqual(state.nextHistoryRequestLine, 3)

        // A snapshot of the new epoch keeps working as before.
        state.apply(try snapshot(["scrollback_lines": 5, "scrollback_base_line": 0, "scrollback_epoch": 2]))
        XCTAssertEqual(state.nextHistoryRequestLine, 5, "nothing loaded yet: the first page ends at the cutoff")
    }

    func testWidthChangeWaitsForANewEpochOnlyWithEpochs() throws {
        let current = KoreTerminalPaneRenderState()
        current.apply(try snapshot(["scrollback_lines": 10, "scrollback_epoch": 1]))
        current.updateServerHistory(pages(6..<10), baseLine: 0, epoch: 1)
        current.resize(cols: 30, rows: 4)
        XCTAssertFalse(current.historyAvailable, "the daemon reflowed into a new epoch")

        let legacy = KoreTerminalPaneRenderState()
        legacy.apply(try snapshot(["scrollback_lines": 10]))
        legacy.updateServerHistory(pages(6..<10))
        legacy.resize(cols: 30, rows: 4)
        XCTAssertTrue(legacy.historyAvailable, "older daemons: pages are reloaded as before")
        XCTAssertEqual(legacy.nextHistoryRequestLine, 10)
    }

    func testOlderEpochPagesAreIgnored() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["scrollback_lines": 10, "scrollback_epoch": 2]))
        state.updateServerHistory(pages(6..<10), baseLine: 0, epoch: 2, totalLines: 10)
        state.updateServerHistory(pages(0..<10), baseLine: 0, epoch: 1, totalLines: 50)
        XCTAssertTrue(state.historyAvailable, "a late page does not disable history")
        XCTAssertEqual(state.historyEpoch, 2)
        XCTAssertEqual(state.serverFirstLine, 6)
    }

    func testAfterAWidthChangeAProbeAdoptsTheNewEpoch() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["scrollback_lines": 10, "scrollback_epoch": 1]))
        state.updateServerHistory(pages(6..<10), baseLine: 0, epoch: 1, totalLines: 10)
        state.resize(cols: 30, rows: 4)
        XCTAssertFalse(state.historyAvailable)
        XCTAssertNil(state.nextHistoryRequestLine)
        XCTAssertTrue(state.needsOlderHistory, "at the top: a probe is wanted")
        XCTAssertTrue(state.takeHistoryProbe())
        XCTAssertFalse(state.takeHistoryProbe(), "one probe at a time")
        state.updateServerHistory(pages(0..<6), baseLine: 0, epoch: 1, totalLines: 10)
        XCTAssertFalse(state.historyAvailable, "the reflowed epoch's pages are stale")

        // The reply: epoch 2, the daemon keeps 3..<12 at the new width, newest page 7..<12.
        state.updateServerHistory(pages(7..<12), baseLine: 3, epoch: 2, totalLines: 9)
        XCTAssertTrue(state.historyAvailable)
        XCTAssertEqual(state.historyEpoch, 2)
        XCTAssertEqual(state.historyCutoff, 12, "the engine holds no scrollback, so all 9 lines are pages")
        XCTAssertEqual(state.serverFirstLine, 7)
        XCTAssertEqual(state.nextHistoryRequestLine, 7, "paging goes on in the new numbering")
        state.scroll(by: state.maxScrollOffset)
        let top = try XCTUnwrap(state.publish())
        XCTAssertEqual(screenText(top), ["h7", "h8", "h9", "h10"])

        state.cancelHistoryProbe()
        XCTAssertFalse(state.needsHistoryProbe)
    }

    func testShrinkingHistoryKeepsTheSelectionInRange() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["scrollback_lines": 4, "viewport_ansi": "now"]))
        state.updateServerHistory([0: "old0", 1: "old1", 2: "old2", 3: "old3"])
        state.scroll(by: state.maxScrollOffset)
        _ = state.publish()
        // Select old1 through old2.
        state.beginSelection(at: KoreGridPoint(row: 1, col: 0))
        state.extendSelection(to: KoreGridPoint(row: 2, col: 3))
        XCTAssertEqual(state.selectedText(), "old1\nold2")

        // Lines 0 and 1 leave the document: the selection keeps old2.
        state.updateServerHistory([2: "old2", 3: "old3"])
        let selection = try XCTUnwrap(state.selection)
        XCTAssertEqual(min(selection.start, selection.end), KoreGridPoint(row: 0, col: 0), "clamped, not negative")
        XCTAssertEqual(state.selectedText(), "old2", "clamped to the first remaining line, no stray rows")

        // All of its lines leave: the selection is dropped.
        state.updateServerHistory([3: "old3"])
        XCTAssertNil(state.selectedText())
        XCTAssertNil(state.selection)

        // A selection on the screen is unaffected and moves with the history above it.
        state.updateServerHistory([2: "old2", 3: "old3"])
        state.scrollToBottom()
        _ = state.publish()
        state.beginSelection(at: KoreGridPoint(row: 0, col: 0))
        state.extendSelection(to: KoreGridPoint(row: 0, col: 2))
        XCTAssertEqual(state.selectedText(), "now")
        state.updateServerHistory([3: "old3"])
        XCTAssertEqual(state.selectedText(), "now")
        state.updateServerHistory([:])
        XCTAssertEqual(state.selectedText(), "now")
    }

    // MARK: Engine pruning

    private func feedLines(_ state: KoreTerminalPaneRenderState, _ range: ClosedRange<Int>) {
        var text = ""
        for i in range { text += "\r\nline\(i)" }
        state.feed(Data(text.utf8))
    }

    func testEnginePruningIsCounted() {
        let engine = KoreVTEngine(cols: 80, rows: 4, scrollback: 1000)
        XCTAssertEqual(engine.takePrunedRowCount(), 0)
        var pruned = 0
        for block in 0..<200 {
            var text = ""
            for i in 0..<10 { text += "line\(block * 10 + i + 1)\r\n" }
            engine.feed(text)
            pruned += engine.takePrunedRowCount() ?? -100_000
        }
        XCTAssertGreaterThan(pruned, 0, "the scrollback filled up")
        let first = engine.text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: 0, col: 79),
                                in: .screen, rectangle: false, unwrap: false)
        XCTAssertEqual(first, "line\(pruned + 1)", "the count matches the rows that left the top")
    }

    func testSelectionAndScrollPositionSurvivePruning() throws {
        let state = KoreTerminalPaneRenderState(cols: 80, rows: 4, scrollback: 1000)
        state.apply(try snapshot(["size": ["cols": 80, "rows": 4]]))
        feedLines(state, 1...990)
        _ = state.publish()
        // Scroll so that line 980 is on screen, then select it.
        state.scroll(by: 10)
        let view = try XCTUnwrap(state.publish())
        let row = try XCTUnwrap(screenText(view).firstIndex(of: "line980"))
        state.beginSelection(at: KoreGridPoint(row: row, col: 2), granularity: .line)
        XCTAssertEqual(state.selectedText(), "line980")

        // More output: libghostty prunes a page (hundreds of rows) from the
        // top while line 980 stays in the scrollback.
        let before = state.engine.scrollbackRowCount
        for start in stride(from: 991, through: 1191, by: 10) {
            feedLines(state, start...(start + 9))
            _ = state.publish()
        }
        XCTAssertLessThan(state.engine.scrollbackRowCount, before + 210, "the test must cross a prune")
        XCTAssertEqual(state.selectedText(), "line980", "the selection stays on its text")
        let still = try XCTUnwrap(state.grid)
        XCTAssertTrue(screenText(still).contains("line980"), "the scrolled-back view stays on its text")
        XCTAssertEqual(state.selection?.start.row, row, "and on the same screen row")
    }

    func testSelectionOfPrunedRowsIsDropped() throws {
        let state = KoreTerminalPaneRenderState(cols: 80, rows: 4, scrollback: 1000)
        state.apply(try snapshot(["size": ["cols": 80, "rows": 4]]))
        feedLines(state, 1...20)
        _ = state.publish()
        state.scroll(by: state.maxScrollOffset)
        _ = state.publish()
        state.beginSelection(at: KoreGridPoint(row: 1, col: 0), granularity: .line)
        XCTAssertEqual(state.selectedText(), "line1")
        feedLines(state, 21...1500)
        _ = state.publish()
        XCTAssertNil(state.selectedText(), "its text left the scrollback")
    }

    // MARK: Word, line and select-all

    func testWordRanges() {
        func cells(_ text: String) -> [KoreCell] {
            text.map { KoreCell(text: String($0)) }
        }
        let row = cells("ls -la /tmp/x.txt (ok)")
        XCTAssertEqual(KoreTerminalPaneRenderState.wordRange(in: row, at: 0), 0...1)
        XCTAssertEqual(KoreTerminalPaneRenderState.wordRange(in: row, at: 4), 3...5, "-la")
        XCTAssertEqual(KoreTerminalPaneRenderState.wordRange(in: row, at: 10), 7...16, "/tmp/x.txt is one word")
        XCTAssertEqual(KoreTerminalPaneRenderState.wordRange(in: row, at: 18), 18...18, "a boundary character alone")
        XCTAssertEqual(KoreTerminalPaneRenderState.wordRange(in: row, at: 2), 2...2, "a single blank")
        // A wide character and its spacer cell.
        var wide = cells("a ")
        wide.append(KoreCell(text: "中", width: 2))
        wide.append(KoreCell(text: "", width: 0))
        wide.append(KoreCell(text: "文", width: 2))
        wide.append(KoreCell(text: "", width: 0))
        XCTAssertEqual(KoreTerminalPaneRenderState.wordRange(in: wide, at: 3), 2...5)
    }

    func testDoubleTripleClickAndSelectAll() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "alpha beta.txt\r\ngamma delta\r\nepsilon"]))
        _ = state.publish()

        state.beginSelection(at: KoreGridPoint(row: 0, col: 8), granularity: .word)
        XCTAssertEqual(state.selectedText(), "beta.txt", "double click selects the word at once")
        state.extendSelection(to: KoreGridPoint(row: 1, col: 2))
        XCTAssertEqual(state.selectedText(), "beta.txt\ngamma", "dragging extends by whole words")

        state.beginSelection(at: KoreGridPoint(row: 1, col: 7), granularity: .line)
        XCTAssertEqual(state.selectedText(), "gamma delta")
        state.extendSelection(to: KoreGridPoint(row: 2, col: 0))
        XCTAssertEqual(state.selectedText(), "gamma delta\nepsilon")

        state.selectAll()
        XCTAssertEqual(state.selectedText(), "alpha beta.txt\ngamma delta\nepsilon")
    }

    func testSelectAllIncludesHistory() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["scrollback_lines": 2, "viewport_ansi": "now"]))
        state.updateServerHistory([0: "old0", 1: "old1"])
        state.selectAll()
        XCTAssertEqual(state.selectedText(), "old0\nold1\nnow")
    }

    func testDragPastTheTopAutoscrolls() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot())
        feedLines(state, 1...20)
        let bottom = try XCTUnwrap(state.publish())
        XCTAssertEqual(rowText(bottom, 3), "line20")
        state.beginSelection(at: KoreGridPoint(row: 3, col: 5))
        state.extendSelection(to: KoreGridPoint(row: 0, col: 0))
        XCTAssertFalse(state.autoscrollSelection(toward: KoreGridPoint(row: 2, col: 0)), "inside the grid: no scrolling")
        for _ in 0..<3 {
            XCTAssertTrue(state.autoscrollSelection(toward: KoreGridPoint(row: -1, col: 0)))
        }
        XCTAssertEqual(state.scrollOffset, 3)
        XCTAssertEqual(state.selectedText(), (14...20).map { "line\($0)" }.joined(separator: "\n"),
                       "the selection grows into the rows scrolled in")
        // Below the bottom edge of a view that already follows output.
        state.scrollToBottom()
        _ = state.publish()
        XCTAssertFalse(state.autoscrollSelection(toward: KoreGridPoint(row: 9, col: 0)))
    }
}
