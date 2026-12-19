import XCTest
import KoreProtocol
@testable import KoreTerminalCore
#if canImport(Metal)
import Metal
#endif

final class KoreTerminalPaneRenderStateTests: XCTestCase {
    private let esc = "\u{1B}"

    private func snapshot(_ fields: [String: Any] = [:]) throws -> ViewportSnapshot {
        var json: [String: Any] = [
            "size": ["cols": 20, "rows": 4, "pixel_w": 160, "pixel_h": 64],
            "cursor": ["x": 0, "y": 0, "visible": true, "style": 0],
            "mode_bits": KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap,
            "seq": 42,
            "scrollback_lines": 0,
            "viewport_ansi": "",
        ]
        json.merge(fields) { $1 }
        let data = try JSONSerialization.data(withJSONObject: json)
        return try JSONDecoder().decode(ViewportSnapshot.self, from: data)
    }

    private func rowText(_ grid: KoreTerminalGrid, _ row: Int) -> String {
        var text = grid.row(row).filter { $0.width > 0 }.map(\.text).joined()
        while text.hasSuffix(" ") { text.removeLast() }
        return text
    }

    private func screenText(_ grid: KoreTerminalGrid) -> [String] {
        (0..<grid.rows).map { rowText(grid, $0) }
    }

    /// Publishes and checks the generation/dirtyRows contract against the
    /// previously published grid.
    @discardableResult
    private func publishChecked(_ state: KoreTerminalPaneRenderState, file: StaticString = #filePath,
                                line: UInt = #line) -> KoreTerminalGrid? {
        let previous = state.grid
        guard let grid = state.publish() else { return nil }
        XCTAssertEqual(grid.generation, (previous?.generation ?? 0) + 1, "generation", file: file, line: line)
        XCTAssertNotEqual(grid.sourceID, 0, file: file, line: line)
        XCTAssertEqual(grid.sourceID, state.sourceID, file: file, line: line)
        XCTAssertTrue(grid.isTracked, file: file, line: line)
        XCTAssertEqual(state.grid, grid, file: file, line: line)
        if let previous, previous.sourceID == grid.sourceID {
            XCTAssertTrue(grid.directlyFollows(previous), file: file, line: line)
        }
        if let previous, previous.sourceID == grid.sourceID, previous.cols == grid.cols, previous.rows == grid.rows {
            XCTAssertEqual(grid.dirtyRows, KoreGridDiff.changedRows(from: previous, to: grid),
                           "dirtyRows must equal a full row diff", file: file, line: line)
        } else {
            XCTAssertNil(grid.dirtyRows, file: file, line: line)
        }
        return grid
    }

    func testNothingIsPublishedBeforeTheFirstSnapshot() {
        let state = KoreTerminalPaneRenderState(cols: 20, rows: 4)
        XCTAssertTrue(state.isAwaitingSnapshot)
        XCTAssertNil(state.publish())
        XCTAssertFalse(state.feed(Data("dropped".utf8)))
        XCTAssertFalse(state.hasPendingChanges)
        XCTAssertNil(state.publish())
    }

    func testSnapshotThenDataPublishesContentsWithConsecutiveGenerations() throws {
        let state = KoreTerminalPaneRenderState(cols: 80, rows: 24)
        state.apply(try snapshot(["viewport_ansi": "hello\r\nworld", "cursor": ["x": 5, "y": 1, "visible": true, "style": 0]]))
        let first = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(first.generation, 1)
        XCTAssertEqual(first.cols, 20)
        XCTAssertEqual(first.rows, 4)
        XCTAssertEqual(screenText(first), ["hello", "world", "", ""])
        XCTAssertNil(first.dirtyRows, "the first grid has nothing to diff against")

        XCTAssertTrue(state.feed(Data("!\r\nnext".utf8)))
        let second = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(second.generation, 2)
        XCTAssertEqual(screenText(second), ["hello", "world!", "next", ""])
        XCTAssertEqual(second.dirtyRows, IndexSet([1, 2]))
        XCTAssertEqual(second.cursor.row, 2)
        XCTAssertEqual(second.cursor.col, 4)
    }

    func testBurstOfFeedsPublishesOnce() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot())
        publishChecked(state)
        for i in 0..<500 {
            state.feed(Data("\r\(esc)[2K\(i)".utf8))
        }
        let grid = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(grid.generation, 2)
        XCTAssertEqual(rowText(grid, 0), "499")
        XCTAssertEqual(grid.dirtyRows, IndexSet([0]))
        XCTAssertNil(state.publish(), "nothing changed since the last publish")
    }

    func testUnchangedGridIsNotPublished() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "same"]))
        let first = try XCTUnwrap(publishChecked(state))
        state.feed(Data("\(esc)[0m".utf8))
        XCTAssertTrue(state.hasPendingChanges)
        XCTAssertNil(state.publish())
        XCTAssertEqual(state.grid?.generation, first.generation)
        state.feed(Data("x".utf8))
        XCTAssertEqual(publishChecked(state)?.generation, first.generation + 1)
    }

    func testCursorOnlyChangePublishesEmptyDirtyRows() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "abc"]))
        publishChecked(state)
        state.feed(Data("\(esc)[3;5H".utf8))
        let grid = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(grid.dirtyRows, IndexSet())
        XCTAssertEqual(grid.cursor.row, 2)
        XCTAssertEqual(grid.cursor.col, 4)
    }

    func testScrollingOutputMarksEveryShiftedRow() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "a\r\nb\r\nc\r\nd", "cursor": ["x": 1, "y": 3, "visible": true, "style": 0]]))
        publishChecked(state)
        state.feed(Data("\r\ne".utf8))
        let grid = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(screenText(grid), ["b", "c", "d", "e"])
        XCTAssertEqual(grid.dirtyRows, IndexSet(0..<4))
    }

    func testDirtyRowsMatchAFullDiffForRandomOutput() throws {
        var generator = SplitMix64(seed: 0x6B6F7265)
        let pieces = [
            "word ", "\r\n", "\(esc)[1;31mred\(esc)[0m", "\(esc)[2J", "\(esc)[H", "\(esc)[3;7H", "\(esc)[K",
            "\(esc)[1L", "\(esc)[1M", "\(esc)[2P", "\(esc)[@", "界", "e\u{301}", "\(esc)[?1049h", "\(esc)[?1049l",
            "\(esc)[7m inv \(esc)[27m", "\(esc)[2;3r", "\(esc)[r", "\(esc)D", "\(esc)M", "\t", "\u{8}",
            "\(esc)]0;title\u{7}", "\(esc)[?25l", "\(esc)[?25h", "0123456789abcdefghijklmnop",
        ]
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "seed"]))
        publishChecked(state)
        for _ in 0..<400 {
            let count = Int(generator.next() % 4) + 1
            for _ in 0..<count {
                state.feed(Data(pieces[Int(generator.next() % UInt64(pieces.count))].utf8))
            }
            if generator.next() % 7 == 0 { state.scroll(by: Int(generator.next() % 5) - 2) }
            publishChecked(state)
        }
    }

    func testSourceIDIsFixedUntilAGap() throws {
        let state = KoreTerminalPaneRenderState()
        let source = state.sourceID
        XCTAssertNotEqual(source, 0)
        XCTAssertNotEqual(KoreTerminalPaneRenderState().sourceID, source, "each pane has its own source")
        state.apply(try snapshot(["viewport_ansi": "a"]))
        let first = try XCTUnwrap(publishChecked(state))
        state.feed(Data("b".utf8))
        state.resize(cols: 30, rows: 5)
        let second = try XCTUnwrap(publishChecked(state))
        state.apply(try snapshot(["viewport_ansi": "re-seeded", "seq": 50]))
        let third = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual([first.sourceID, second.sourceID, third.sourceID], [source, source, source],
                       "snapshots and resizes keep the source")

        state.resetForGap()
        XCTAssertNotEqual(state.sourceID, source)
        XCTAssertNil(state.publish(), "nothing is published until the next snapshot")
        state.apply(try snapshot(["viewport_ansi": "after gap", "seq": 90]))
        let afterGap = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(afterGap.sourceID, state.sourceID)
        XCTAssertEqual(afterGap.generation, third.generation + 1, "generations keep increasing across sources")
        XCTAssertNil(afterGap.dirtyRows, "nothing is relative to the discarded screen")
        XCTAssertFalse(afterGap.directlyFollows(third))
    }

    func testGapPublishesEvenWhenTheScreenLooksTheSame() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot())
        let blank = try XCTUnwrap(publishChecked(state))
        state.resetForGap()
        state.apply(try snapshot(["seq": 9]))
        let reset = try XCTUnwrap(state.publish(), "a new source is always published")
        XCTAssertEqual(reset.cells, blank.cells)
        XCTAssertNotEqual(reset.sourceID, blank.sourceID)
        XCTAssertFalse(reset.isSameSnapshot(as: blank))
    }

    func testGapResetsAndWaitsForTheNextSnapshot() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "before gap"]))
        publishChecked(state)

        state.resetForGap()
        XCTAssertTrue(state.isAwaitingSnapshot)
        XCTAssertFalse(state.feed(Data("lost bytes".utf8)))
        XCTAssertNil(state.publish(), "the old screen stays up instead of a blank grid")

        state.apply(try snapshot(["viewport_ansi": "after gap", "seq": 99,
                                  "cursor": ["x": 9, "y": 0, "visible": true, "style": 0]]))
        XCTAssertFalse(state.isAwaitingSnapshot)
        state.feed(Data("!".utf8))
        let restored = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(rowText(restored, 0), "after gap!")
        XCTAssertEqual(restored.generation, 2)
    }

    func testResizePublishesAFullGrid() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "abc"]))
        publishChecked(state)
        state.resize(cols: 30, rows: 6)
        let grid = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(grid.cols, 30)
        XCTAssertEqual(grid.rows, 6)
        XCTAssertNil(grid.dirtyRows)
        XCTAssertEqual(rowText(grid, 0), "abc")
        state.resize(cols: 30, rows: 6)
        XCTAssertFalse(state.hasPendingChanges, "resizing to the same size changes nothing")
    }

    private func numberedLines(_ state: KoreTerminalPaneRenderState, _ range: ClosedRange<Int>) {
        state.feed(Data(range.map { "line\($0)" }.joined(separator: "\r\n").utf8))
    }

    func testScrollingIntoEngineScrollback() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot())
        numberedLines(state, 1...10)
        let bottom = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(screenText(bottom), ["line7", "line8", "line9", "line10"])
        XCTAssertEqual(state.maxScrollOffset, 6)

        XCTAssertTrue(state.scroll(by: 2))
        let scrolled = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(screenText(scrolled), ["line5", "line6", "line7", "line8"])
        XCTAssertFalse(scrolled.cursor.visible, "the cursor is below the view")

        // Output while scrolled back keeps the view on the same lines.
        state.feed(Data("\r\nline11".utf8))
        let anchored = try XCTUnwrap(publishChecked(state) ?? state.grid)
        XCTAssertEqual(screenText(anchored), ["line5", "line6", "line7", "line8"])
        XCTAssertEqual(state.scrollOffset, 3)

        XCTAssertTrue(state.scroll(by: 100))
        XCTAssertEqual(state.scrollOffset, state.maxScrollOffset)
        let topGrid = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(rowText(topGrid, 0), "line1")
        XCTAssertFalse(state.needsOlderHistory, "the snapshot reported no daemon history")

        XCTAssertTrue(state.scrollToBottom())
        let back = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(screenText(back), ["line8", "line9", "line10", "line11"])
        XCTAssertTrue(back.cursor.visible)
        XCTAssertFalse(state.scrollToBottom())
    }

    func testAlternateScreenHasNoScrollback() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["scrollback_lines": 50]))
        numberedLines(state, 1...10)
        state.feed(Data("\(esc)[?1049hfull screen app".utf8))
        publishChecked(state)
        XCTAssertEqual(state.maxScrollOffset, 0)
        XCTAssertFalse(state.scroll(by: 3))
        XCTAssertFalse(state.needsOlderHistory)
    }

    func testServerHistorySitsAboveEngineScrollback() throws {
        let state = KoreTerminalPaneRenderState()
        // The daemon held 10 history lines when the snapshot was taken.
        state.apply(try snapshot(["scrollback_lines": 10, "viewport_ansi": "s1\r\ns2\r\ns3\r\ns4",
                                  "cursor": ["x": 2, "y": 3, "visible": true, "style": 0]]))
        state.feed(Data("\r\ns5".utf8))
        publishChecked(state)
        XCTAssertEqual(state.historyCutoff, 10)
        XCTAssertEqual(state.nextHistoryRequestLine, 10)
        XCTAssertEqual(state.maxScrollOffset, 1)

        state.scroll(by: 1)
        publishChecked(state)
        XCTAssertTrue(state.needsOlderHistory)

        // A page covering lines 6..<11: line 10 is "s1", already in the
        // engine's scrollback, so only 6...9 are used.
        var page: [Int: String] = [:]
        for i in 6...9 { page[i] = "h\(i)" }
        page[10] = "s1"
        state.updateServerHistory(page)
        XCTAssertEqual(state.serverFirstLine, 6)
        XCTAssertEqual(state.nextHistoryRequestLine, 6)
        XCTAssertEqual(state.maxScrollOffset, 5)
        let unchanged = try XCTUnwrap(state.grid)
        XCTAssertEqual(screenText(unchanged), ["s1", "s2", "s3", "s4"], "loading above the view keeps it in place")
        XCTAssertNil(state.publish(), "the visible rows did not change")

        state.scroll(by: 10)
        let top = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(screenText(top), ["h6", "h7", "h8", "h9"])
        XCTAssertTrue(state.needsOlderHistory)

        state.scroll(by: -2)
        let middle = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(screenText(middle), ["h8", "h9", "s1", "s2"])
    }

    func testServerHistoryKeepsStylesAndCutsLongLines() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["scrollback_lines": 1]))
        state.updateServerHistory([0: "\(esc)[1;31mred\(esc)[0m and a line far wider than twenty columns"])
        state.scroll(by: 1)
        let grid = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(rowText(grid, 0), "red and a line far w")
        XCTAssertTrue(grid[0, 0].style.bold)
        XCTAssertNotNil(grid[0, 0].style.foreground)
        XCTAssertFalse(grid[0, 4].style.bold)
    }

    func testSelectionTextOnScreen() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "alpha beta\r\ngamma delta\r\nepsilon"]))
        publishChecked(state)

        state.beginSelection(at: KoreGridPoint(row: 0, col: 6))
        XCTAssertNil(state.selection, "a click alone selects nothing")
        XCTAssertNil(state.selectedText())
        state.extendSelection(to: KoreGridPoint(row: 1, col: 4))
        XCTAssertEqual(state.selection, KoreGridSelection(start: KoreGridPoint(row: 0, col: 6), end: KoreGridPoint(row: 1, col: 4)))
        XCTAssertEqual(state.selectedText(), "beta\ngamma")

        state.beginSelection(at: KoreGridPoint(row: 2, col: 2), rectangular: true)
        state.extendSelection(to: KoreGridPoint(row: 0, col: 4))
        XCTAssertEqual(state.selectedText(), "pha\nmma\nsil")

        // Points outside the grid are clamped to it.
        state.beginSelection(at: KoreGridPoint(row: -3, col: -1))
        state.extendSelection(to: KoreGridPoint(row: 99, col: 99))
        XCTAssertEqual(state.selectedText(), "alpha beta\ngamma delta\nepsilon")

        state.clearSelection()
        XCTAssertNil(state.selection)
        XCTAssertNil(state.selectedText())
    }

    func testSelectionFollowsTextWhileScrolledAndAcrossHistory() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["scrollback_lines": 2]))
        state.updateServerHistory([0: "old0", 1: "old1"])
        numberedLines(state, 1...6)
        publishChecked(state)
        // Document: old0 old1 | line1 line2 | line3 line4 line5 line6
        state.scroll(by: state.maxScrollOffset)
        let top = try XCTUnwrap(publishChecked(state))
        XCTAssertEqual(screenText(top), ["old0", "old1", "line1", "line2"])

        state.beginSelection(at: KoreGridPoint(row: 1, col: 1))
        state.extendSelection(to: KoreGridPoint(row: 3, col: 3))
        XCTAssertEqual(state.selectedText(), "ld1\nline1\nline")

        state.scroll(by: -2)
        publishChecked(state)
        XCTAssertEqual(state.selection, KoreGridSelection(start: KoreGridPoint(row: -1, col: 1), end: KoreGridPoint(row: 1, col: 3)))
        XCTAssertEqual(state.selectedText(), "ld1\nline1\nline", "scrolling does not change the selected text")
    }

    func testGapAndSnapshotClearTheSelection() throws {
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "text"]))
        publishChecked(state)
        state.beginSelection(at: KoreGridPoint(row: 0, col: 0))
        state.extendSelection(to: KoreGridPoint(row: 0, col: 3))
        XCTAssertEqual(state.selectedText(), "text")
        state.resetForGap()
        XCTAssertNil(state.selection)
        state.apply(try snapshot(["viewport_ansi": "text"]))
        XCTAssertNil(state.selectedText())
    }

    // MARK: - Renderer handoff

    func testMetalRendererRebuildsExactlyThePublishedDirtyRows() throws {
        #if canImport(Metal) && canImport(CoreText)
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot(["viewport_ansi": "one\r\ntwo\r\nthree", "cursor": ["x": 5, "y": 2, "visible": true, "style": 0]]))
        renderer.update(grid: try XCTUnwrap(state.publish()))
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet(0..<4), "the first grid is built in full")

        state.feed(Data("\r\n\(esc)[1;32mfour\(esc)[0m".utf8))
        let grid = try XCTUnwrap(state.publish())
        XCTAssertEqual(grid.dirtyRows, IndexSet([3]))
        renderer.update(grid: grid)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([3]), "consecutive generations use dirtyRows")

        // A skipped grid makes the renderer diff instead, with the same result.
        state.feed(Data("\(esc)[1;1Hx".utf8))
        _ = try XCTUnwrap(state.publish())
        state.feed(Data("\(esc)[2;1Hy".utf8))
        renderer.update(grid: try XCTUnwrap(state.publish()))
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([0, 1]))

        // After a gap the next grid has a new source, so the renderer does
        // not take any row hint from it although the generation is
        // consecutive: it compares every row against what it last drew.
        let beforeGap = try XCTUnwrap(renderer.grid)
        state.resetForGap()
        state.apply(try snapshot(["viewport_ansi": "one\r\ntwo\r\nthree"]))
        let reseeded = try XCTUnwrap(state.publish())
        XCTAssertEqual(reseeded.generation, beforeGap.generation + 1)
        XCTAssertFalse(reseeded.directlyFollows(beforeGap))
        renderer.update(grid: reseeded)
        XCTAssertEqual(renderer.lastRebuiltRows, KoreGridDiff.changedRows(from: beforeGap, to: reseeded))
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([0, 1, 3]))
        #else
        throw XCTSkip("Metal unavailable")
        #endif
    }

    // MARK: - Frame coalescing

    func testCoalescerRequestsOneFramePerBurst() {
        var requests = 0
        let coalescer = KoreFrameCoalescer<String> { requests += 1 }
        for _ in 0..<1_000 {
            coalescer.markDirty("a")
            coalescer.markDirty("b")
        }
        XCTAssertEqual(requests, 1)
        XCTAssertTrue(coalescer.isFrameRequested)
        XCTAssertEqual(coalescer.takeFrame(), ["a", "b"])
        XCTAssertFalse(coalescer.isFrameRequested)
        XCTAssertEqual(coalescer.takeFrame(), [])

        coalescer.markDirty("a")
        XCTAssertEqual(requests, 2)
        coalescer.remove("a")
        XCTAssertEqual(coalescer.takeFrame(), [])
    }

    func testCoalescedFramesPublishOneGridPerFrame() throws {
        var frames = 0
        let coalescer = KoreFrameCoalescer<String> { frames += 1 }
        let state = KoreTerminalPaneRenderState()
        state.apply(try snapshot())
        var published: [KoreTerminalGrid] = []
        for frame in 0..<3 {
            for i in 0..<200 {
                state.feed(Data("\r\(frame)-\(i)".utf8))
                coalescer.markDirty("pane")
            }
            for _ in coalescer.takeFrame() {
                if let grid = state.publish() { published.append(grid) }
            }
        }
        XCTAssertEqual(frames, 3)
        XCTAssertEqual(published.map(\.generation), [1, 2, 3])
        XCTAssertEqual(published.last.map { rowText($0, 0) }, "2-199")
    }
}

/// Deterministic generator so the random-output test is reproducible.
private struct SplitMix64 {
    private var state: UInt64
    init(seed: UInt64) { state = seed }
    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        return z ^ (z >> 31)
    }
}
