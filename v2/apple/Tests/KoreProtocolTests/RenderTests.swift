import XCTest
@testable import KoreProtocol

/// Glyph source that hands out a fixed-size entry per distinct key, so the
/// instance builder can be tested without CoreText.
private final class FakeGlyphs: KoreGlyphSource {
    var entries: [KoreGlyphKey: KoreGlyphEntry] = [:]
    var requests: [KoreGlyphKey] = []
    var colorTexts: Set<String> = ["🚀"]

    func glyph(for key: KoreGlyphKey) -> KoreGlyphEntry? {
        requests.append(key)
        if key.text.trimmingCharacters(in: .whitespaces).isEmpty { return nil }
        if let entry = entries[key] { return entry }
        let entry = KoreGlyphEntry(atlasOrigin: SIMD2(UInt16(entries.count * 10), 0), size: SIMD2(8, 12),
                                   offset: SIMD2(1, 2), isColor: colorTexts.contains(key.text))
        entries[key] = entry
        return entry
    }
}

private let metrics = KoreCellMetrics(cellWidth: 10, cellHeight: 20, baseline: 15, underlineY: 17,
                                      strikethroughY: 10, strokeThickness: 1, scale: 2)

final class RenderTypesTests: XCTestCase {
    func testInstanceStridesMatchShaderLayout() {
        XCTAssertEqual(MemoryLayout<KoreRectInstance>.stride, 24)
        XCTAssertEqual(MemoryLayout<KoreGlyphInstance>.stride, 24)
        XCTAssertEqual(MemoryLayout<KoreRenderUniforms>.stride, 40)
        XCTAssertEqual(MemoryLayout<KoreRenderUniforms>.offset(of: \.cursorCell), 24)
        XCTAssertEqual(MemoryLayout<KoreRenderUniforms>.offset(of: \.flags), 32)
    }

    func testGridSizeFittingUsesPointCellSize() {
        XCTAssertEqual(metrics.pointSize, CGSize(width: 5, height: 10))
        let size = metrics.gridSize(fitting: CGSize(width: 108, height: 54), inset: 4)
        XCTAssertEqual(size.cols, 20)
        XCTAssertEqual(size.rows, 4)
    }

    func testSelectionColumnsLinearAndRectangular() {
        let linear = KoreGridSelection(start: KoreGridPoint(row: 3, col: 5), end: KoreGridPoint(row: 1, col: 2))
        XCTAssertEqual(linear.columns(inRow: 1, cols: 10), 2..<10)
        XCTAssertEqual(linear.columns(inRow: 2, cols: 10), 0..<10)
        XCTAssertEqual(linear.columns(inRow: 3, cols: 10), 0..<6)
        XCTAssertNil(linear.columns(inRow: 4, cols: 10))
        let block = KoreGridSelection(start: KoreGridPoint(row: 1, col: 7), end: KoreGridPoint(row: 3, col: 2), rectangular: true)
        XCTAssertEqual(block.columns(inRow: 2, cols: 10), 2..<8)
        XCTAssertTrue(block.contains(row: 3, col: 7, cols: 10))
        XCTAssertFalse(block.contains(row: 3, col: 8, cols: 10))
    }
}

final class AtlasPackerTests: XCTestCase {
    func testPlacementsDoNotOverlapAndRespectPadding() {
        var packer = KoreAtlasPacker(width: 64, height: 64, padding: 1)
        var rects: [(SIMD2<Int>, Int, Int)] = []
        let sizes = [(10, 12), (10, 12), (7, 12), (20, 6), (10, 12), (30, 12), (5, 5), (12, 11)]
        for (w, h) in sizes {
            guard let origin = packer.insert(width: w, height: h) else { return XCTFail("atlas full too early") }
            XCTAssertGreaterThanOrEqual(origin.x, 1)
            XCTAssertGreaterThanOrEqual(origin.y, 1)
            XCTAssertLessThanOrEqual(origin.x + w + 1, 64)
            XCTAssertLessThanOrEqual(origin.y + h + 1, 64)
            rects.append((origin, w, h))
        }
        for i in rects.indices {
            for j in rects.indices where j > i {
                let a = rects[i], b = rects[j]
                let separate = a.0.x + a.1 + 1 <= b.0.x || b.0.x + b.1 + 1 <= a.0.x
                    || a.0.y + a.2 + 1 <= b.0.y || b.0.y + b.2 + 1 <= a.0.y
                XCTAssertTrue(separate, "rect \(i) overlaps rect \(j)")
            }
        }
    }

    func testSimilarHeightsShareShelvesAndVeryShortGlyphsDoNot() {
        var packer = KoreAtlasPacker(width: 256, height: 256)
        _ = packer.insert(width: 10, height: 12)
        _ = packer.insert(width: 10, height: 11)
        XCTAssertEqual(packer.shelves.count, 1)
        _ = packer.insert(width: 4, height: 3)
        XCTAssertEqual(packer.shelves.count, 2, "a 3px glyph should not waste a 12px shelf")
    }

    func testFullAtlasReturnsNilAndGrowKeepsPlacements() {
        var packer = KoreAtlasPacker(width: 32, height: 32)
        let first = packer.insert(width: 30, height: 30)
        XCTAssertEqual(first, SIMD2(1, 1))
        XCTAssertNil(packer.insert(width: 10, height: 10))
        XCTAssertNil(packer.insert(width: 40, height: 4), "wider than the atlas")
        packer.grow(toWidth: 64, height: 64)
        let second = packer.insert(width: 10, height: 10)
        XCTAssertNotNil(second)
        XCTAssertGreaterThanOrEqual(second!.x + second!.y, 32)
        XCTAssertEqual(packer.shelves.first?.y, 1, "existing shelves stay where they were")
    }
}

final class ColorResolverTests: XCTestCase {
    private let fg = KoreANSIColor(red: 1, green: 1, blue: 1)
    private let bg = KoreANSIColor(red: 0, green: 0, blue: 0)

    func testDefaultsUseGridColorsAndSkipBackground() {
        let colors = KoreColorResolver.resolve(KoreANSIStyle(), defaultForeground: fg, defaultBackground: bg)
        XCTAssertEqual(colors.foreground, SIMD4(255, 255, 255, 255))
        XCTAssertEqual(colors.background, SIMD4(0, 0, 0, 255))
        XCTAssertFalse(colors.hasBackground)
        XCTAssertEqual(colors.decoration, colors.foreground)
    }

    func testInverseSwapsDefaultsAndForcesBackground() {
        let colors = KoreColorResolver.resolve(KoreANSIStyle(inverse: true), defaultForeground: fg, defaultBackground: bg)
        XCTAssertEqual(colors.foreground, SIMD4(0, 0, 0, 255))
        XCTAssertEqual(colors.background, SIMD4(255, 255, 255, 255))
        XCTAssertTrue(colors.hasBackground)
    }

    func testInverseWithExplicitColors() {
        let red = KoreANSIColor(red: 1, green: 0, blue: 0)
        let blue = KoreANSIColor(red: 0, green: 0, blue: 1)
        let colors = KoreColorResolver.resolve(KoreANSIStyle(foreground: red, background: blue, inverse: true),
                                               defaultForeground: fg, defaultBackground: bg)
        XCTAssertEqual(colors.foreground, SIMD4(0, 0, 255, 255))
        XCTAssertEqual(colors.background, SIMD4(255, 0, 0, 255))
    }

    func testDimBlendsTowardBackgroundAndUnderlineColorWins() {
        let green = KoreANSIColor(red: 0, green: 1, blue: 0)
        let colors = KoreColorResolver.resolve(KoreANSIStyle(underlineColor: green, dim: true),
                                               defaultForeground: fg, defaultBackground: bg)
        XCTAssertEqual(colors.foreground, SIMD4(128, 128, 128, 255))
        XCTAssertEqual(colors.decoration, SIMD4(0, 255, 0, 255))
    }

    func testChannelsClampAndRejectNaN() {
        let wild = KoreANSIColor(red: 2, green: -1, blue: .nan)
        XCTAssertEqual(KoreColorResolver.rgba(wild, alpha: 0.5), SIMD4(255, 0, 0, 128))
    }
}

final class InstanceBuilderTests: XCTestCase {
    private func makeGrid() -> KoreTerminalGrid {
        var grid = KoreTerminalGrid(cols: 6, rows: 2)
        grid[0, 0] = KoreCell(text: "a", style: KoreANSIStyle(background: KoreANSIColor(red: 1, green: 0, blue: 0)))
        grid[0, 1] = KoreCell(text: "中", width: 2, style: KoreANSIStyle(bold: true))
        grid[0, 2] = KoreCell(text: "", width: 0)
        grid[0, 3] = KoreCell(text: "e\u{301}", style: KoreANSIStyle(italic: true))
        grid[0, 4] = KoreCell(text: "🚀", width: 2)
        grid[0, 5] = KoreCell(text: "", width: 0)
        return grid
    }

    func testBackgroundsGlyphsAndWideCells() {
        let grid = makeGrid()
        let glyphs = FakeGlyphs()
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(grid, glyphs: glyphs)

        XCTAssertEqual(builder.backgrounds.count, 12)
        XCTAssertEqual(builder.backgrounds[0].origin, SIMD2(0, 0))
        XCTAssertEqual(builder.backgrounds[0].size, SIMD2(10, 20))
        XCTAssertEqual(builder.backgrounds[0].color, SIMD4(255, 0, 0, 255))
        XCTAssertTrue(builder.backgrounds[1].isEmpty, "default background is left to the clear colour")

        let wide = builder.glyphs[1]
        XCTAssertEqual(wide.cell, SIMD2(1, 0))
        XCTAssertTrue(builder.glyphs[2].isEmpty, "spacer cells draw nothing")
        XCTAssertTrue(builder.glyphs[5].isEmpty)
        XCTAssertEqual(builder.glyphs[4].flags, KoreGlyphInstance.colorGlyphFlag)
        XCTAssertEqual(builder.glyphs[6...].filter { !$0.isEmpty }.count, 0, "blank row has no glyphs")

        let keys = Set(glyphs.requests.filter { !$0.text.trimmingCharacters(in: .whitespaces).isEmpty })
        XCTAssertTrue(keys.contains(KoreGlyphKey(text: "中", variant: .bold, span: 2)))
        XCTAssertTrue(keys.contains(KoreGlyphKey(text: "e\u{301}", variant: .italic, span: 1)), "combining cluster is one key")
        XCTAssertTrue(keys.contains(KoreGlyphKey(text: "🚀", variant: [], span: 2)))
    }

    func testWideBackgroundSpansTwoCells() {
        var grid = KoreTerminalGrid(cols: 4, rows: 1)
        grid[0, 1] = KoreCell(text: "日", width: 2, style: KoreANSIStyle(background: KoreANSIColor(red: 0, green: 0, blue: 1)))
        grid[0, 2] = KoreCell(text: "", width: 0)
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(grid, glyphs: FakeGlyphs())
        XCTAssertEqual(builder.backgrounds[1].origin, SIMD2(10, 0))
        XCTAssertEqual(builder.backgrounds[1].size, SIMD2(20, 20))
        XCTAssertTrue(builder.backgrounds[2].isEmpty)
    }

    func testWideCellAtRightEdgeIsClamped() {
        var grid = KoreTerminalGrid(cols: 3, rows: 1)
        grid[0, 2] = KoreCell(text: "日", width: 2, style: KoreANSIStyle(background: KoreANSIColor(red: 0, green: 0, blue: 1)))
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(grid, glyphs: FakeGlyphs())
        XCTAssertEqual(builder.backgrounds[2].size, SIMD2(10, 20))
    }

    func testUnderlineStylesProduceExpectedRects() {
        var grid = KoreTerminalGrid(cols: 10, rows: 6)
        for (row, sub) in [1, 2, 3, 4, 5].enumerated() {
            for col in 2..<5 {
                grid[row, col] = KoreCell(text: "x", style: KoreANSIStyle(underlineStyle: sub, underline: true))
            }
        }
        grid[5, 0] = KoreCell(text: "s", style: KoreANSIStyle(strikethrough: true))
        grid[5, 1] = KoreCell(text: "o", style: KoreANSIStyle(overline: true))
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(grid, glyphs: FakeGlyphs())

        func rects(_ row: Int) -> [KoreRectInstance] {
            let base = row * builder.decorationSlotsPerRow
            return Array(builder.decorations[base..<(base + builder.decorationCounts[row])])
        }
        // A run of equal cells collapses into one rect spanning all of them.
        XCTAssertEqual(rects(0).count, 1)
        XCTAssertEqual(rects(0)[0].origin, SIMD2(20, 17))
        XCTAssertEqual(rects(0)[0].size, SIMD2(30, 1))
        XCTAssertEqual(rects(0)[0].mode, KoreRectMode.solid.rawValue)

        XCTAssertEqual(rects(1).count, 2, "double underline")
        XCTAssertLessThan(rects(1)[0].origin.y, rects(1)[1].origin.y)
        XCTAssertLessThanOrEqual(rects(1)[1].origin.y + rects(1)[1].size.y, Float(2 * 20))

        XCTAssertEqual(rects(2).map(\.mode), [KoreRectMode.curly.rawValue])
        XCTAssertGreaterThanOrEqual(rects(2)[0].size.y, 3)
        XCTAssertLessThanOrEqual(rects(2)[0].origin.y + rects(2)[0].size.y, Float(3 * 20))
        XCTAssertEqual(rects(3).map(\.mode), [KoreRectMode.dotted.rawValue])
        XCTAssertEqual(rects(4).map(\.mode), [KoreRectMode.dashed.rawValue])

        XCTAssertEqual(rects(5).count, 2)
        XCTAssertEqual(rects(5)[0].origin, SIMD2(0, 100 + 10), "strikethrough")
        XCTAssertEqual(rects(5)[1].origin, SIMD2(10, 100), "overline")
        XCTAssertEqual(builder.totalDecorations, 8)
    }

    /// A width-0 cell with no wide character before it ends the decoration
    /// run, so the underline neither covers it nor shifts onto the next cell.
    func testOrphanSpacerEndsDecorationRun() {
        var grid = KoreTerminalGrid(cols: 3, rows: 1)
        let underlined = KoreANSIStyle(underlineStyle: 1, underline: true)
        grid[0, 0] = KoreCell(text: "a", style: underlined)
        grid[0, 1] = KoreCell(text: "", width: 0, style: underlined)
        grid[0, 2] = KoreCell(text: "b", style: underlined)
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(grid, glyphs: FakeGlyphs())
        XCTAssertEqual(builder.decorationCounts[0], 2)
        XCTAssertEqual(builder.decorations[0].origin.x, 0)
        XCTAssertEqual(builder.decorations[0].size.x, 10)
        XCTAssertEqual(builder.decorations[1].origin.x, 20)
        XCTAssertEqual(builder.decorations[1].size.x, 10)
    }

    /// `cells` is a public array, so a producer can hand over fewer cells
    /// than `cols * rows`. Missing cells draw as blanks instead of reading
    /// past the end of the array.
    func testShortCellArrayBuildsMissingCellsAsBlank() {
        var grid = KoreTerminalGrid(cols: 4, rows: 2)
        grid[0, 0] = KoreCell(text: "x", style: KoreANSIStyle(background: KoreANSIColor(red: 1, green: 0, blue: 0)))
        grid.cells.removeLast(3)
        let builder = KoreInstanceBuilder(metrics: metrics)
        let source = FakeGlyphs()
        builder.build(grid, glyphs: source)
        XCTAssertEqual(builder.glyphs.count, 8)
        XCTAssertFalse(builder.backgrounds[0].isEmpty)
        XCTAssertFalse(builder.glyphs[0].isEmpty)
        XCTAssertTrue((5..<8).allSatisfy { builder.glyphs[$0].isEmpty && builder.backgrounds[$0].isEmpty })
    }

    func testDifferentUnderlineColorsSplitRuns() {
        var grid = KoreTerminalGrid(cols: 4, rows: 1)
        let red = KoreANSIColor(red: 1, green: 0, blue: 0)
        grid[0, 0] = KoreCell(text: "a", style: KoreANSIStyle(underlineStyle: 1, underline: true))
        grid[0, 1] = KoreCell(text: "b", style: KoreANSIStyle(underlineColor: red, underlineStyle: 1, underline: true))
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(grid, glyphs: FakeGlyphs())
        XCTAssertEqual(builder.decorationCounts[0], 2)
        XCTAssertEqual(builder.decorations[1].color, SIMD4(255, 0, 0, 255))
    }

    func testRebuildingOneRowLeavesOthersUntouched() {
        var grid = makeGrid()
        let glyphs = FakeGlyphs()
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(grid, glyphs: glyphs)
        let row0 = Array(builder.glyphs[0..<6])
        grid[1, 0] = KoreCell(text: "z", style: KoreANSIStyle(underline: true))
        glyphs.requests.removeAll()
        let rebuilt = builder.build(grid, rows: IndexSet([1, 99]), glyphs: glyphs)
        XCTAssertEqual(rebuilt, IndexSet([1]), "out-of-range rows are ignored")
        XCTAssertEqual(Array(builder.glyphs[0..<6]), row0)
        XCTAssertFalse(builder.glyphs[6].isEmpty)
        XCTAssertEqual(builder.decorationCounts[1], 1)
        XCTAssertFalse(glyphs.requests.contains { $0.text == "a" }, "row 0 glyphs were not looked up again")
    }

    func testClearingDecorationsEmptiesStaleSlots() {
        var grid = KoreTerminalGrid(cols: 3, rows: 1)
        grid[0, 0] = KoreCell(text: "a", style: KoreANSIStyle(strikethrough: true, overline: true))
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(grid, glyphs: FakeGlyphs())
        XCTAssertEqual(builder.decorationCounts[0], 2)
        grid[0, 0] = KoreCell(text: "a")
        builder.build(grid, rows: IndexSet([0]), glyphs: FakeGlyphs())
        XCTAssertEqual(builder.decorationCounts[0], 0)
        XCTAssertTrue(builder.decorations.allSatisfy(\.isEmpty))
    }

    func testResizeReallocates() {
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(KoreTerminalGrid(cols: 4, rows: 2), glyphs: FakeGlyphs())
        builder.build(KoreTerminalGrid(cols: 7, rows: 3), rows: IndexSet([0]), glyphs: FakeGlyphs())
        XCTAssertEqual(builder.cols, 7)
        XCTAssertEqual(builder.backgrounds.count, 21)
        XCTAssertEqual(builder.decorations.count, 21 * KoreInstanceBuilder.decorationsPerCell)
    }

    /// Performance note: a 200x60 grid with a style change every few cells.
    func testInstanceBufferBuildTime200x60() {
        let grid = KoreSampleGrid.dense(cols: 200, rows: 60)
        let glyphs = FakeGlyphs()
        let builder = KoreInstanceBuilder(metrics: metrics)
        builder.build(grid, glyphs: glyphs)
        let iterations = 20
        let start = DispatchTime.now().uptimeNanoseconds
        for _ in 0..<iterations {
            builder.build(grid, glyphs: glyphs)
        }
        let perBuild = Double(DispatchTime.now().uptimeNanoseconds - start) / Double(iterations) / 1_000_000
        print(String(format: "[perf] KoreInstanceBuilder full 200x60 build: %.3f ms/frame", perBuild))
        XCTAssertGreaterThan(builder.totalDecorations, 0)
        // Generous bound for unoptimised debug builds on CI; the figure above
        // is the number to read.
        XCTAssertLessThan(perBuild, 250)
    }
}

final class OverlayBuilderTests: XCTestCase {
    func testFocusedBlockCursorUnderlaysAndRecolorsText() {
        var grid = KoreTerminalGrid(cols: 5, rows: 2)
        grid.cursor = KoreGridCursor(col: 2, row: 1, shape: .block)
        let cursor = KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: .standard, focused: true)
        XCTAssertEqual(cursor.underlay.count, 1)
        XCTAssertTrue(cursor.overlay.isEmpty)
        XCTAssertEqual(cursor.underlay[0].origin, SIMD2(20, 20))
        XCTAssertEqual(cursor.blockCell, SIMD2(2, 1))
        XCTAssertEqual(cursor.textColor, KoreColorResolver.rgba(grid.defaultBackground))
    }

    func testUnfocusedBlockIsHollow() {
        var grid = KoreTerminalGrid(cols: 5, rows: 2)
        grid.cursor = KoreGridCursor(col: 0, row: 0, shape: .block)
        let cursor = KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: .standard, focused: false)
        XCTAssertTrue(cursor.underlay.isEmpty)
        XCTAssertNil(cursor.blockCell)
        XCTAssertEqual(cursor.overlay.count, 4)
        let union = cursor.overlay.reduce(into: (minX: Float.infinity, maxX: -Float.infinity)) {
            $0.minX = min($0.minX, $1.origin.x); $0.maxX = max($0.maxX, $1.origin.x + $1.size.x)
        }
        XCTAssertEqual(union.minX, 0)
        XCTAssertEqual(union.maxX, 10)
    }

    func testBarUnderlineAndWideCursor() {
        var grid = KoreTerminalGrid(cols: 5, rows: 1)
        grid[0, 1] = KoreCell(text: "中", width: 2)
        grid[0, 2] = KoreCell(text: "", width: 0)
        grid.cursor = KoreGridCursor(col: 2, row: 0, shape: .underline)
        let underline = KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: .standard, focused: true)
        XCTAssertEqual(underline.overlay[0].origin.x, 10, "cursor on a spacer moves to the wide cell")
        XCTAssertEqual(underline.overlay[0].size.x, 20)
        XCTAssertEqual(underline.overlay[0].origin.y + underline.overlay[0].size.y, 20)

        grid.cursor.shape = .bar
        let bar = KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: .standard, focused: true)
        XCTAssertEqual(bar.overlay[0].size.y, 20)
        XCTAssertLessThan(bar.overlay[0].size.x, 10)

        grid.cursor.shape = .block
        let block = KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: .standard, focused: true)
        XCTAssertTrue(block.blockIsWide)
    }

    func testHiddenBlinkingAndOutOfRangeCursors() {
        var grid = KoreTerminalGrid(cols: 5, rows: 1)
        grid.cursor = KoreGridCursor(col: 0, row: 0, visible: false)
        XCTAssertTrue(KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: .standard, focused: true).underlay.isEmpty)
        grid.cursor = KoreGridCursor(col: 0, row: 0, blinking: true)
        XCTAssertTrue(KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: .standard, focused: true, blinkOn: false).underlay.isEmpty)
        XCTAssertFalse(KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: .standard, focused: true, blinkOn: true).underlay.isEmpty)
        grid.cursor = KoreGridCursor(col: 5, row: 0)
        XCTAssertTrue(KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: .standard, focused: true).underlay.isEmpty)
    }

    func testSelectionRectsPerRowAndWideExtension() {
        var grid = KoreTerminalGrid(cols: 6, rows: 3)
        grid[2, 2] = KoreCell(text: "中", width: 2)
        grid[2, 3] = KoreCell(text: "", width: 0)
        let selection = KoreGridSelection(start: KoreGridPoint(row: 0, col: 4), end: KoreGridPoint(row: 2, col: 2))
        let rects = KoreOverlayBuilder.selection(selection, grid: grid, metrics: metrics, theme: .standard)
        XCTAssertEqual(rects.count, 3)
        XCTAssertEqual(rects[0].origin, SIMD2(40, 0))
        XCTAssertEqual(rects[0].size.x, 20)
        XCTAssertEqual(rects[1].size.x, 60)
        XCTAssertEqual(rects[2].size.x, 40, "selection ending on a wide char covers its spacer")
        XCTAssertLessThan(rects[0].color.w, 255)
        XCTAssertTrue(KoreOverlayBuilder.selection(nil, grid: grid, metrics: metrics, theme: .standard).isEmpty)
    }

    func testPreeditLayoutShiftsToFitAndClipsWideCharacters() {
        // "中文a" (5 cells) at col 4 of 8 shifts left to start at col 3.
        let grid = KoreTerminalGrid(cols: 8, rows: 2)
        let glyphs = FakeGlyphs()
        let shifted = KoreOverlayBuilder.preedit(KorePreedit(text: "中文a", cursorCol: 4, cursorRow: 1), grid: grid,
                                                 metrics: metrics, theme: .standard, glyphs: glyphs)
        XCTAssertEqual(shifted.cells, [KorePreeditCell(text: "中", col: 3, span: 2), KorePreeditCell(text: "文", col: 5, span: 2),
                                       KorePreeditCell(text: "a", col: 7, span: 1)])
        XCTAssertEqual(shifted.backgrounds.map(\.origin), [SIMD2(30, 20), SIMD2(50, 20), SIMD2(70, 20)])
        XCTAssertEqual(shifted.backgrounds.map(\.size.x), [20, 20, 10])
        XCTAssertTrue(shifted.backgrounds.allSatisfy { $0.color == KoreColorResolver.rgba(grid.defaultBackground) })
        XCTAssertEqual(shifted.glyphs.map(\.cell), [SIMD2(3, 1), SIMD2(5, 1), SIMD2(7, 1)])
        XCTAssertTrue(shifted.glyphs.allSatisfy { $0.color == KoreColorResolver.rgba(grid.defaultForeground) })
        XCTAssertEqual(glyphs.requests.map(\.span), [2, 2, 1])
        XCTAssertEqual(shifted.decorations.count, 2, "one underline and the caret")
        let underline = shifted.decorations[0]
        XCTAssertEqual(underline.origin, SIMD2(30, 20 + metrics.underlineY))
        XCTAssertEqual(underline.size, SIMD2(50, metrics.strokeThickness))
        // The caret after the last cell stays inside the grid.
        let caret = shifted.decorations[1]
        XCTAssertEqual(caret.size, SIMD2(3, metrics.cellHeight))
        XCTAssertEqual(caret.origin, SIMD2(80 - 3, 20))
        XCTAssertEqual(caret.color, KoreColorResolver.rgba(KoreRenderTheme.standard.cursorColor))

        // Wider than the grid: clipped, and a wide char is never split.
        let narrow = KoreTerminalGrid(cols: 3, rows: 1)
        let clipped = KoreOverlayBuilder.preedit(KorePreedit(text: "中文", cursorCol: 0, cursorRow: 0), grid: narrow,
                                                 metrics: metrics, theme: .standard, glyphs: FakeGlyphs())
        XCTAssertEqual(clipped.cells, [KorePreeditCell(text: "中", col: 0, span: 2)])
        XCTAssertEqual(clipped.decorations[0].size.x, 20)
        XCTAssertEqual(clipped.decorations[1].origin.x, 20)

        // Caret inside the text sits before the Character at that offset.
        let inside = KoreOverlayBuilder.preedit(KorePreedit(text: "zh", cursorCol: 2, cursorRow: 0, caret: 1), grid: grid,
                                                metrics: metrics, theme: .standard, glyphs: FakeGlyphs())
        XCTAssertEqual(inside.decorations[1].origin.x, 30)

        // Rows outside the grid and empty text draw nothing.
        for preedit in [KorePreedit(text: "a", cursorCol: 0, cursorRow: 2), KorePreedit(text: "a", cursorCol: 0, cursorRow: -1),
                        KorePreedit(text: "", cursorCol: 0, cursorRow: 0)] {
            let result = KoreOverlayBuilder.preedit(preedit, grid: grid, metrics: metrics, theme: .standard, glyphs: FakeGlyphs())
            XCTAssertTrue(result.isEmpty)
            XCTAssertEqual(result, KorePreeditInstances())
        }
    }
}

final class DirtyRowTests: XCTestCase {
    func testChangedRowsDetectsCellEdits() {
        let old = KoreTerminalGrid(cols: 4, rows: 3)
        var new = old
        new[1, 2] = KoreCell(text: "x")
        XCTAssertEqual(KoreGridDiff.changedRows(from: old, to: new), IndexSet([1]))
        new[2, 0] = KoreCell(text: " ", style: KoreANSIStyle(bold: true))
        XCTAssertEqual(KoreGridDiff.changedRows(from: old, to: new), IndexSet([1, 2]))
        XCTAssertEqual(KoreGridDiff.changedRows(from: old, to: old), IndexSet())
    }

    func testIncomparableGridsReturnNil() {
        let old = KoreTerminalGrid(cols: 4, rows: 3)
        XCTAssertNil(KoreGridDiff.changedRows(from: nil, to: old))
        XCTAssertNil(KoreGridDiff.changedRows(from: old, to: KoreTerminalGrid(cols: 5, rows: 3)))
        var recolored = old
        recolored.defaultBackground = KoreANSIColor(red: 1, green: 1, blue: 1)
        XCTAssertNil(KoreGridDiff.changedRows(from: old, to: recolored))
    }

    func testUploadTrackerDeliversEachRowToEveryBuffer() {
        var tracker = KoreRowUploadTracker(bufferCount: 3, rows: 4)
        XCTAssertEqual(tracker.takeStaleRows(for: 0), IndexSet(0..<4), "first frame uploads everything")
        _ = tracker.takeStaleRows(for: 1)
        _ = tracker.takeStaleRows(for: 2)
        tracker.markDirty(IndexSet([2, 10]))
        XCTAssertEqual(tracker.takeStaleRows(for: 0), IndexSet([2]))
        tracker.markDirty(IndexSet([3]))
        XCTAssertEqual(tracker.takeStaleRows(for: 1), IndexSet([2, 3]))
        XCTAssertEqual(tracker.takeStaleRows(for: 2), IndexSet([2, 3]))
        XCTAssertEqual(tracker.takeStaleRows(for: 0), IndexSet([3]))
        XCTAssertEqual(tracker.takeStaleRows(for: 0), IndexSet())
        tracker.markAllDirty(rows: 2)
        XCTAssertEqual(tracker.staleRows(in: 1), IndexSet(0..<2))
    }
}

final class SampleGridTests: XCTestCase {
    func testSampleGridHasWideCellsWithSpacersAndCursor() {
        let grid = KoreSampleGrid.make(cols: 80, rows: 24)
        XCTAssertEqual(grid.cells.count, 80 * 24)
        var wide = 0
        for row in 0..<grid.rows {
            for col in 0..<grid.cols where grid[row, col].width == 2 {
                wide += 1
                XCTAssertLessThan(col + 1, grid.cols)
                XCTAssertEqual(grid[row, col + 1].width, 0, "wide cell at \(row),\(col) lacks a spacer")
            }
        }
        XCTAssertGreaterThan(wide, 10)
        let styles = grid.cells.map(\.style)
        XCTAssertEqual(Set(styles.filter(\.underline).map(\.underlineStyle)), [1, 2, 3, 4, 5])
        XCTAssertTrue(styles.contains(where: \.inverse))
        XCTAssertTrue(styles.contains(where: \.strikethrough))
        XCTAssertTrue(styles.contains(where: \.dim))
        XCTAssertTrue(grid.cursor.visible)
        XCTAssertGreaterThan(grid.cursor.col, 0)
    }

    func testSampleGridSurvivesTinySizes() {
        let grid = KoreSampleGrid.make(cols: 3, rows: 2)
        XCTAssertEqual(grid.cells.count, 6)
        XCTAssertEqual(KoreSampleGrid.make(cols: 0, rows: 0).cells.count, 0)
    }

    /// A wide character cannot fit in one column. It must not write its
    /// spacer into the next row (or past the last cell).
    func testSampleGridWithOneColumnHasNoWideCells() {
        for rows in [200, 260, 400] {
            let grid = KoreSampleGrid.make(cols: 1, rows: rows)
            XCTAssertEqual(grid.cells.count, rows)
            XCTAssertTrue(grid.cells.allSatisfy { $0.width == 1 }, "\(rows) rows")
        }
    }
}

#if canImport(CoreText)
final class GlyphAtlasTests: XCTestCase {
    private let font = KoreTerminalFont(pointSize: 13, scale: 2)

    func testMetricsAreDevicePixelIntegers() {
        let m = font.metrics
        XCTAssertGreaterThan(m.cellWidth, 10)
        XCTAssertGreaterThan(m.cellHeight, m.cellWidth)
        XCTAssertEqual(m.cellWidth, m.cellWidth.rounded())
        XCTAssertEqual(m.cellHeight, m.cellHeight.rounded())
        XCTAssertLessThan(m.baseline, m.cellHeight)
        XCTAssertLessThanOrEqual(m.underlineY + m.strokeThickness, m.cellHeight)
        XCTAssertLessThan(m.strikethroughY, m.baseline)
        let retina = KoreTerminalFont.metrics(pointSize: 13, scale: 2)
        let standard = KoreTerminalFont.metrics(pointSize: 13, scale: 1)
        XCTAssertEqual(retina.cellWidth, standard.cellWidth * 2, accuracy: 1.5)
    }

    func testUnknownOrProportionalFontFallsBackToSystemMonospaced() {
        let system = CTFontCopyPostScriptName(KoreTerminalFont(pointSize: 13, scale: 2).font(for: [])) as String
        for name in ["Helvetica", "NoSuchFont-Kore-Test"] {
            let resolved = KoreTerminalFont(name: name, pointSize: 13, scale: 2)
            XCTAssertEqual(CTFontCopyPostScriptName(resolved.font(for: [])) as String, system, name)
            XCTAssertTrue(KoreTerminalFont.isMonospaced(resolved.font(for: [])), name)
            XCTAssertEqual(KoreTerminalFont.metrics(name: name, pointSize: 13, scale: 2), resolved.metrics)
        }
        XCTAssertFalse(KoreTerminalFont.isMonospaced(CTFontCreateWithName("Helvetica" as CFString, 26, nil)))
    }

    func testInstalledMonospacedFontIsKeptByFamilyOrPostScriptName() {
        for name in ["Menlo", "Menlo-Regular", "menlo"] {
            let font = KoreTerminalFont(name: name, pointSize: 13, scale: 2)
            XCTAssertEqual(CTFontCopyFamilyName(font.font(for: [])) as String, "Menlo", name)
        }
    }

    func testCachesAndSkipsBlanks() {
        let atlas = KoreGlyphAtlas(font: font, initialSize: 256)
        XCTAssertNil(atlas.glyph(for: KoreGlyphKey(text: " ")))
        let a = atlas.glyph(for: KoreGlyphKey(text: "A"))
        XCTAssertNotNil(a)
        XCTAssertEqual(atlas.glyph(for: KoreGlyphKey(text: "A")), a)
        XCTAssertEqual(atlas.rasterizedCount, 1)
        let bold = atlas.glyph(for: KoreGlyphKey(text: "A", variant: .bold))
        XCTAssertNotEqual(bold?.atlasOrigin, a?.atlasOrigin)
        XCTAssertNotNil(atlas.grayscale.dirtyRegion)
        atlas.markUploaded()
        XCTAssertNil(atlas.grayscale.dirtyRegion)
    }

    func testGlyphSitsOnBaselineInsideCell() throws {
        let m = font.metrics
        let raster = try XCTUnwrap(KoreGlyphAtlas.rasterize(KoreGlyphKey(text: "x"), font: font))
        XCTAssertFalse(raster.isColor)
        XCTAssertGreaterThanOrEqual(raster.offset.x, 0)
        XCTAssertLessThanOrEqual(Float(raster.offset.x + raster.width), m.cellWidth + 1)
        // "x" has no descender: its bottom row is at the baseline.
        XCTAssertEqual(Float(raster.offset.y + raster.height), m.baseline, accuracy: 1.5)
        XCTAssertTrue(raster.pixels.contains(255) || raster.pixels.max()! > 200)
    }

    func testEmojiIsColorAndCJKCoversTwoCells() throws {
        let emoji = try XCTUnwrap(KoreGlyphAtlas.rasterize(KoreGlyphKey(text: "🚀", span: 2), font: font))
        XCTAssertTrue(emoji.isColor)
        XCTAssertEqual(emoji.pixels.count, emoji.width * emoji.height * 4)
        let cjk = try XCTUnwrap(KoreGlyphAtlas.rasterize(KoreGlyphKey(text: "中", span: 2), font: font))
        XCTAssertFalse(cjk.isColor)
        XCTAssertGreaterThan(Float(cjk.width), font.metrics.cellWidth * 1.1)
        XCTAssertLessThanOrEqual(Float(cjk.offset.x + cjk.width), font.metrics.cellWidth * 2 + 2)
    }

    func testTextInsideColorClusterIsNotBlack() throws {
        // The red square has no white pixels, so any opaque white comes from "A".
        let raster = try XCTUnwrap(KoreGlyphAtlas.rasterize(KoreGlyphKey(text: "A\u{1F7E5}", span: 2), font: font))
        XCTAssertTrue(raster.isColor)
        var white = 0
        var black = 0
        for index in stride(from: 0, to: raster.pixels.count, by: 4) {
            let (r, g, b, a) = (raster.pixels[index], raster.pixels[index + 1], raster.pixels[index + 2], raster.pixels[index + 3])
            guard a > 200 else { continue }
            if r > 200, g > 200, b > 200 { white += 1 }
            if r < 30, g < 30, b < 30 { black += 1 }
        }
        XCTAssertGreaterThan(white, 10, "text run drawn with the white context fill")
        XCTAssertEqual(black, 0, "no run falls back to a black fill")
    }

    func testCombiningClusterIsOneGlyphTallerThanBase() throws {
        let base = try XCTUnwrap(KoreGlyphAtlas.rasterize(KoreGlyphKey(text: "e"), font: font))
        let accented = try XCTUnwrap(KoreGlyphAtlas.rasterize(KoreGlyphKey(text: "e\u{301}"), font: font))
        XCTAssertGreaterThan(accented.height, base.height)
        XCTAssertLessThan(accented.offset.y, base.offset.y)
    }

    func testAtlasGrowsThenResetsAtMaxSize() {
        let atlas = KoreGlyphAtlas(font: font, initialSize: 64, maxSize: 128)
        var sawGrowth = false
        for scalar in 0x4E00..<0x4E00 + 200 {
            _ = atlas.glyph(for: KoreGlyphKey(text: String(Unicode.Scalar(scalar)!), span: 2))
            if atlas.grayscale.width > 64 { sawGrowth = true }
        }
        XCTAssertTrue(sawGrowth)
        XCTAssertEqual(atlas.grayscale.width, 128)
        XCTAssertGreaterThan(atlas.resetCount, 0)
        XCTAssertNotNil(atlas.glyph(for: KoreGlyphKey(text: "Z")))
    }

    func testAtlasSizesAreCapped() {
        let atlas = KoreGlyphAtlas(font: font)
        XCTAssertEqual(atlas.maxSize, 4096)
        XCTAssertEqual(atlas.maxColorSize, 2048)
        XCTAssertLessThanOrEqual(atlas.maxSize * atlas.maxSize + atlas.maxColorSize * atlas.maxColorSize * 4, 32 << 20,
                                 "both atlases together stay within 32 MB per copy")

        let small = KoreGlyphAtlas(font: font, initialSize: 64, maxSize: 256, maxColorSize: 64)
        XCTAssertEqual(small.color.width, 32)
        for scalar in 0x1F600..<0x1F600 + 40 {
            _ = small.glyph(for: KoreGlyphKey(text: String(Unicode.Scalar(scalar)!), span: 2))
            XCTAssertLessThanOrEqual(small.color.width, 64)
        }
        XCTAssertEqual(small.color.width, 64, "colour atlas grew to its own limit")
        XCTAssertEqual(small.grayscale.width, 64, "coverage atlas did not grow with it")
        XCTAssertGreaterThan(small.resetCount, 0, "a full colour atlas resets instead of growing")
    }

    func testGlyphTooLargeForAtlasIsBlankAndDoesNotReset() throws {
        let big = KoreTerminalFont(pointSize: 40, scale: 2)
        let atlas = KoreGlyphAtlas(font: big, initialSize: 32, maxSize: 32, maxColorSize: 32)
        let dot = try XCTUnwrap(atlas.glyph(for: KoreGlyphKey(text: ".")))
        XCTAssertNil(atlas.glyph(for: KoreGlyphKey(text: "M")), "taller than the whole atlas")
        XCTAssertNil(atlas.glyph(for: KoreGlyphKey(text: "M")))
        XCTAssertEqual(atlas.resetCount, 0, "an unplaceable glyph must not empty the atlas")
        XCTAssertEqual(atlas.rasterizedCount, 2, "the unplaceable key is cached as blank")
        XCTAssertEqual(atlas.glyph(for: KoreGlyphKey(text: ".")), dot)
    }

    func testRealAtlasBuildTime200x60() {
        let grid = KoreSampleGrid.dense(cols: 200, rows: 60)
        let atlas = KoreGlyphAtlas(font: font)
        let builder = KoreInstanceBuilder(metrics: font.metrics)
        let coldStart = DispatchTime.now().uptimeNanoseconds
        builder.build(grid, glyphs: atlas)
        let cold = Double(DispatchTime.now().uptimeNanoseconds - coldStart) / 1_000_000
        let warmStart = DispatchTime.now().uptimeNanoseconds
        for _ in 0..<10 { builder.build(grid, glyphs: atlas) }
        let warm = Double(DispatchTime.now().uptimeNanoseconds - warmStart) / 10 / 1_000_000
        print(String(format: "[perf] 200x60 with CoreText atlas: cold %.2f ms (%d glyphs rasterized), warm %.3f ms/frame",
                     cold, atlas.rasterizedCount, warm))
        XCTAssertGreaterThan(atlas.cachedGlyphCount, 50)
    }
}
#endif

#if canImport(Metal) && canImport(CoreText)
import ImageIO
import Metal
import UniformTypeIdentifiers

/// Writes BGRA pixels for manual inspection (`KORE_RENDER_SNAPSHOT=/tmp/x.png swift test`).
private func writePNG(_ bgra: [UInt8], width: Int, height: Int, to url: URL) throws {
    var bytes = bgra
    let info = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
    let image = try bytes.withUnsafeMutableBytes { raw -> CGImage in
        let context = try XCTUnwrap(CGContext(data: raw.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                              bytesPerRow: width * 4, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: info.rawValue))
        return try XCTUnwrap(context.makeImage())
    }
    let destination = try XCTUnwrap(CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil))
    CGImageDestinationAddImage(destination, image, nil)
    XCTAssertTrue(CGImageDestinationFinalize(destination))
}

/// Offscreen render target that reads back BGRA pixels on unified and
/// discrete GPUs alike: the target is `.private` and each frame blits it
/// into a shared buffer.
private final class OffscreenTarget {
    let width: Int
    let height: Int
    let texture: MTLTexture
    let readback: MTLBuffer

    init(device: MTLDevice, width: Int, height: Int) throws {
        self.width = width
        self.height = height
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: KoreMetalRenderer.colorPixelFormat,
                                                                  width: width, height: height, mipmapped: false)
        descriptor.usage = [.renderTarget, .shaderRead]
        descriptor.storageMode = .private
        texture = try XCTUnwrap(device.makeTexture(descriptor: descriptor))
        readback = try XCTUnwrap(device.makeBuffer(length: width * height * 4, options: .storageModeShared))
    }

    convenience init(renderer: KoreMetalRenderer, cols: Int, rows: Int) throws {
        try self.init(device: renderer.device, width: Int(renderer.metrics.cellWidth) * cols,
                      height: Int(renderer.metrics.cellHeight) * rows)
    }

    /// Encodes and commits one frame plus its readback without waiting.
    func submit(_ renderer: KoreMetalRenderer) throws -> MTLCommandBuffer {
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = texture
        let commandBuffer = try XCTUnwrap(renderer.commandQueue.makeCommandBuffer())
        XCTAssertTrue(renderer.encode(into: commandBuffer, pass: pass, viewportSize: SIMD2(Float(width), Float(height))))
        let blit = try XCTUnwrap(commandBuffer.makeBlitCommandEncoder())
        blit.copy(from: texture, sourceSlice: 0, sourceLevel: 0, sourceOrigin: MTLOrigin(),
                  sourceSize: MTLSize(width: width, height: height, depth: 1),
                  to: readback, destinationOffset: 0, destinationBytesPerRow: width * 4,
                  destinationBytesPerImage: width * height * 4)
        blit.endEncoding()
        commandBuffer.commit()
        return commandBuffer
    }

    /// Pixels of the last submitted frame; call after it completed.
    func pixels() -> [UInt8] {
        Array(UnsafeRawBufferPointer(start: readback.contents(), count: readback.length))
    }

    func render(_ renderer: KoreMetalRenderer) throws -> [UInt8] {
        let commandBuffer = try submit(renderer)
        commandBuffer.waitUntilCompleted()
        XCTAssertNil(commandBuffer.error)
        return pixels()
    }
}

final class MetalRendererTests: XCTestCase {
    /// BGRA pixel at the centre of a cell.
    private func cellPixel(_ pixels: [UInt8], target: OffscreenTarget, renderer: KoreMetalRenderer,
                           row: Int, col: Int) -> (b: UInt8, g: UInt8, r: UInt8, a: UInt8) {
        let x = Int(renderer.metrics.cellWidth) * col + Int(renderer.metrics.cellWidth) / 2
        let y = Int(renderer.metrics.cellHeight) * row + Int(renderer.metrics.cellHeight) / 2
        let index = (y * target.width + x) * 4
        return (pixels[index], pixels[index + 1], pixels[index + 2], pixels[index + 3])
    }

    /// One blank cell, one with an explicit SGR background, one inverse.
    private func opacityGrid() -> KoreTerminalGrid {
        var grid = KoreTerminalGrid(cols: 3, rows: 1)
        var red = KoreANSIStyle()
        red.background = KoreANSIColor(red: 1, green: 0, blue: 0)
        grid[0, 1] = KoreCell(text: " ", style: red)
        var inverse = KoreANSIStyle()
        inverse.inverse = true
        grid[0, 2] = KoreCell(text: " ", style: inverse)
        grid.cursor.visible = false
        return grid
    }

    func testOpaqueIsTheDefaultAndClearsWithFullAlpha() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        XCTAssertTrue(renderer.isOpaque)
        XCTAssertEqual(renderer.clearAlpha, 1)
        XCTAssertEqual(KoreRenderTheme.standard.backgroundOpacity, 0)
        renderer.update(grid: opacityGrid())
        let target = try OffscreenTarget(renderer: renderer, cols: 3, rows: 1)
        let pixels = try target.render(renderer)
        let blank = cellPixel(pixels, target: target, renderer: renderer, row: 0, col: 0)
        XCTAssertEqual(blank.a, 255)
        let background = KoreColorResolver.rgba(KoreANSIStyle.defaultBackground)
        XCTAssertEqual([blank.r, blank.g, blank.b], [background.x, background.y, background.z])
    }

    func testNonOpaqueClearsDefaultBackgroundButKeepsExplicitBackgrounds() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        renderer.isOpaque = false
        XCTAssertEqual(renderer.clearAlpha, 0)
        renderer.update(grid: opacityGrid())
        let target = try OffscreenTarget(renderer: renderer, cols: 3, rows: 1)
        let pixels = try target.render(renderer)

        let blank = cellPixel(pixels, target: target, renderer: renderer, row: 0, col: 0)
        XCTAssertEqual([blank.r, blank.g, blank.b, blank.a], [0, 0, 0, 0], "a blank cell is fully clear")
        let red = cellPixel(pixels, target: target, renderer: renderer, row: 0, col: 1)
        XCTAssertEqual([red.r, red.g, red.b, red.a], [255, 0, 0, 255], "an SGR background stays opaque")
        let inverse = cellPixel(pixels, target: target, renderer: renderer, row: 0, col: 2)
        XCTAssertEqual(inverse.a, 255, "inverse paints the foreground as an opaque background")
    }

    func testNonOpaqueUsesThemeBackgroundOpacityPremultiplied() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        renderer.isOpaque = false
        renderer.theme.backgroundOpacity = 0.5
        XCTAssertEqual(renderer.clearAlpha, 0.5)
        var grid = KoreTerminalGrid(cols: 1, rows: 1, defaultForeground: KoreANSIColor(red: 1, green: 1, blue: 1),
                                    defaultBackground: KoreANSIColor(red: 1, green: 1, blue: 1))
        grid.cursor.visible = false
        renderer.update(grid: grid)
        let target = try OffscreenTarget(renderer: renderer, cols: 1, rows: 1)
        let pixel = cellPixel(try target.render(renderer), target: target, renderer: renderer, row: 0, col: 0)
        for channel in [pixel.r, pixel.g, pixel.b, pixel.a] {
            XCTAssertEqual(Int(channel), 128, accuracy: 1, "premultiplied white at half opacity")
        }

        renderer.theme.backgroundOpacity = 7
        XCTAssertEqual(renderer.clearAlpha, 1, "clamped")
        renderer.theme.backgroundOpacity = .nan
        XCTAssertEqual(renderer.clearAlpha, 0)
        renderer.isOpaque = true
        XCTAssertEqual(renderer.clearAlpha, 1, "an opaque renderer ignores the theme opacity")
    }

    func testAtlasTexturesArePrivate() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        renderer.update(grid: KoreSampleGrid.make(cols: 20, rows: 6))
        let target = try OffscreenTarget(renderer: renderer, cols: 20, rows: 6)
        _ = try target.render(renderer)
        XCTAssertEqual(renderer.coverageTexture?.storageMode, .private)
        XCTAssertEqual(renderer.colorTexture?.storageMode, .private)
        _ = try target.render(renderer)
        XCTAssertEqual(renderer.lastAtlasUploadBytes, 0, "nothing new to stage")
    }

    /// Frames are queued back to back without waiting, as MTKView does, and
    /// each adds glyphs (growing the atlas on the way) while earlier frames
    /// may still be sampling the atlas. Every frame must match a fresh
    /// render of its own grid.
    func testQueuedFramesAddingGlyphsMatchFreshRenders() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let limits = KoreMetalRenderer.AtlasLimits(initialSize: 64, maxSize: 512, maxColorSize: 64)
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2, atlasLimits: limits)
        let cols = 12, rows = 3
        var grid = KoreTerminalGrid(cols: cols, rows: rows)
        grid.sourceID = KoreTerminalGrid.makeSourceID()
        renderer.update(grid: grid)

        var scalar = 0x4E00
        var grids: [KoreTerminalGrid] = []
        var targets: [OffscreenTarget] = []
        var buffers: [MTLCommandBuffer] = []
        var textures: Set<ObjectIdentifier> = []
        for frame in 0..<8 {
            let row = frame % rows
            for col in stride(from: 0, to: cols, by: 2) {
                grid[row, col] = KoreCell(text: String(UnicodeScalar(UInt32(scalar))!), width: 2)
                grid[row, col + 1] = KoreCell(text: "", width: 0)
                scalar += 1
            }
            grid.generation += 1
            grid.dirtyRows = IndexSet([row])
            renderer.update(grid: grid)
            let target = try OffscreenTarget(renderer: renderer, cols: cols, rows: rows)
            buffers.append(try target.submit(renderer))
            XCTAssertGreaterThan(renderer.lastAtlasUploadBytes, 0, "frame \(frame) staged new glyphs")
            textures.insert(ObjectIdentifier(try XCTUnwrap(renderer.coverageTexture)))
            grids.append(grid)
            targets.append(target)
        }
        XCTAssertEqual(renderer.atlas.resetCount, 0)
        XCTAssertGreaterThan(textures.count, 1, "the atlas grew while frames were queued")

        for buffer in buffers {
            buffer.waitUntilCompleted()
            XCTAssertNil(buffer.error)
        }
        for (index, grid) in grids.enumerated() {
            let fresh = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2, atlasLimits: limits)
            fresh.update(grid: grid)
            let expected = try OffscreenTarget(renderer: fresh, cols: cols, rows: rows).render(fresh)
            XCTAssertEqual(targets[index].pixels(), expected, "frame \(index) matches a fresh render")
        }
    }

    func testDirtyRowsAreTrustedOnlyForTheNextGeneration() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        var grid = KoreSampleGrid.make(cols: 20, rows: 10)
        grid.sourceID = 7
        grid.generation = 1
        renderer.update(grid: grid)

        // Consecutive generation: the hint is used as is, even rows that
        // did not actually change.
        grid.generation = 2
        grid[5, 0] = KoreCell(text: "#")
        grid.dirtyRows = IndexSet([5, 6])
        renderer.update(grid: grid)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([5, 6]))

        // Skipped generation: the hint is ignored and rows are diffed.
        grid.generation = 4
        grid[2, 0] = KoreCell(text: "$")
        grid.dirtyRows = IndexSet([8])
        renderer.update(grid: grid)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([2]))

        // Untracked grids (generation 0) are always diffed.
        grid.generation = 0
        grid[3, 0] = KoreCell(text: "%")
        grid.dirtyRows = IndexSet()
        renderer.update(grid: grid)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([3]))

        // An untracked grid followed by generation 1 is not a chain either:
        // 0 + 1 == 1 must not make the hint look consecutive.
        grid.generation = 1
        grid[4, 0] = KoreCell(text: "!")
        grid.dirtyRows = IndexSet()
        renderer.update(grid: grid)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([4]))

        // A chain without a source identity is not trusted.
        grid.sourceID = 0
        grid.generation = 2
        grid[6, 0] = KoreCell(text: "^")
        grid.dirtyRows = IndexSet()
        renderer.update(grid: grid)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([6]))
    }

    /// SwiftUI can reuse one view for another session. The new stream's
    /// generation may happen to follow the old stream's; its dirty rows
    /// describe the new stream only, so every row must be diffed.
    func testDirtyRowsFromAnotherSourceAreNotTrusted() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        var sessionA = KoreSampleGrid.make(cols: 20, rows: 10)
        sessionA.sourceID = KoreTerminalGrid.makeSourceID()
        sessionA.generation = 41
        var sessionB = KoreTerminalGrid(cols: 20, rows: 10)
        sessionB.sourceID = KoreTerminalGrid.makeSourceID()
        XCTAssertNotEqual(sessionA.sourceID, sessionB.sourceID)
        sessionB.generation = 42
        sessionB[0, 0] = KoreCell(text: "B")
        sessionB.dirtyRows = IndexSet([0])
        XCTAssertFalse(sessionB.directlyFollows(sessionA))

        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        renderer.update(grid: sessionA)
        renderer.update(grid: sessionB)
        let changed = try XCTUnwrap(KoreGridDiff.changedRows(from: sessionA, to: sessionB))
        XCTAssertGreaterThan(changed.count, 1)
        XCTAssertEqual(renderer.lastRebuiltRows, changed, "rows of session A that B does not touch are redrawn")

        let fresh = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        fresh.update(grid: sessionB)
        let target = try OffscreenTarget(renderer: renderer, cols: 20, rows: 10)
        XCTAssertEqual(try target.render(renderer), try target.render(fresh), "no rows of session A remain")
    }

    func testZeroViewportEncodesNothingAndKeepsFrameSlot() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        renderer.update(grid: KoreSampleGrid.make(cols: 8, rows: 2))
        let target = try OffscreenTarget(renderer: renderer, cols: 8, rows: 2)
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = target.texture
        // More rejected frames than slots: a leaked slot would block here.
        for size in [SIMD2<Float>(0, 10), SIMD2(10, 0), SIMD2(.nan, 10), SIMD2(0, 0), SIMD2(-1, 5)] {
            let commandBuffer = try XCTUnwrap(renderer.commandQueue.makeCommandBuffer())
            XCTAssertFalse(renderer.encode(into: commandBuffer, pass: pass, viewportSize: size))
        }
        _ = try target.render(renderer)
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet(0..<2), "rejected frames did not consume uploads")
    }

    func testMalformedCellCountIsNormalized() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        var grid = KoreTerminalGrid(cols: 6, rows: 3)
        grid.cursor = KoreGridCursor(col: 5, row: 2)
        renderer.update(grid: grid)
        var short = grid
        short.cells.removeLast(4)
        renderer.selection = KoreGridSelection(start: KoreGridPoint(row: 0, col: 0), end: KoreGridPoint(row: 2, col: 5))
        renderer.update(grid: short)
        XCTAssertEqual(renderer.grid?.cells.count, 18)
        var long = grid
        long.cells.append(contentsOf: repeatElement(KoreCell(text: "z"), count: 5))
        renderer.update(grid: long)
        XCTAssertEqual(renderer.grid?.cells.count, 18)
        _ = try OffscreenTarget(renderer: renderer, cols: 6, rows: 3).render(renderer)
    }

    /// BGRA pixel at absolute coordinates.
    private func pixel(_ pixels: [UInt8], target: OffscreenTarget, x: Int, y: Int) -> [UInt8] {
        let index = (y * target.width + x) * 4
        return Array(pixels[index..<(index + 4)])
    }

    private func bgra(_ color: KoreANSIColor) -> [UInt8] {
        let rgba = KoreColorResolver.rgba(color)
        return [rgba.z, rgba.y, rgba.x, rgba.w]
    }

    func testPreeditDrawsOverGridAndClearsWithoutTouchingIt() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        var grid = KoreTerminalGrid(cols: 6, rows: 1)
        for (col, character) in "abcdef".enumerated() { grid[0, col] = KoreCell(text: String(character)) }
        grid.cursor = KoreGridCursor(col: 1, row: 0)
        renderer.update(grid: grid)
        let normalizedGrid = renderer.grid
        let target = try OffscreenTarget(renderer: renderer, cols: 6, rows: 1)
        // One frame per slot, so later frames upload no rows.
        var original: [UInt8] = []
        for _ in 0..<KoreMetalRenderer.maxFramesInFlight { original = try target.render(renderer) }
        let rebuilt = renderer.lastRebuiltRows

        renderer.setPreedit(text: "中", cursorCol: 1, cursorRow: 0)
        XCTAssertEqual(renderer.preedit, KorePreedit(text: "中", cursorCol: 1, cursorRow: 0))
        let shown = try target.render(renderer)
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet(), "a preedit uploads no grid rows")
        XCTAssertEqual(renderer.lastRebuiltRows, rebuilt, "a preedit rebuilds no grid rows")
        XCTAssertEqual(renderer.grid, normalizedGrid, "the preedit is never written to the grid")
        XCTAssertNotEqual(shown, original)

        // Reference: the same glyph as a width-2 grid cell, with nothing
        // around it that could overhang into cells 1-2.
        var reference = KoreTerminalGrid(cols: 6, rows: 1)
        reference[0, 1] = KoreCell(text: "中", width: 2)
        reference[0, 2] = KoreCell(text: "", width: 0)
        reference.cursor.visible = false
        let fresh = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        fresh.update(grid: reference)
        let expected = try OffscreenTarget(renderer: fresh, cols: 6, rows: 1).render(fresh)

        let cellWidth = Int(renderer.metrics.cellWidth)
        let cellHeight = Int(renderer.metrics.cellHeight)
        let underlineY = renderer.metrics.underlineY
        let underlineRows = Int((underlineY - 0.5).rounded(.up))..<Int((underlineY + renderer.metrics.strokeThickness - 0.5).rounded(.up))
        XCTAssertFalse(underlineRows.isEmpty)
        let background = bgra(grid.defaultBackground)
        let foreground = bgra(grid.defaultForeground)
        var ink = 0
        for y in 0..<cellHeight {
            for x in cellWidth..<(cellWidth * 3) {
                let actual = pixel(shown, target: target, x: x, y: y)
                if underlineRows.contains(y) {
                    XCTAssertEqual(actual, foreground, "underline at (\(x), \(y))")
                } else {
                    XCTAssertEqual(actual, pixel(expected, target: target, x: x, y: y), "glyph pixel at (\(x), \(y))")
                    if actual != background { ink += 1 }
                }
            }
        }
        XCTAssertGreaterThan(ink, 0, "the preedit glyph has ink")

        renderer.setPreedit(text: "中", cursorCol: 1, cursorRow: 0)
        XCTAssertEqual(renderer.preedit?.text, "中", "same value is a no-op")
        renderer.clearPreedit()
        XCTAssertNil(renderer.preedit)
        renderer.clearPreedit()
        XCTAssertEqual(try target.render(renderer), original, "clearing restores the grid as it was")
        XCTAssertEqual(renderer.lastRebuiltRows, rebuilt)
        XCTAssertEqual(renderer.grid, normalizedGrid)

        renderer.setPreedit(text: "x", cursorCol: 0, cursorRow: 0)
        renderer.setPreedit(text: "", cursorCol: 0, cursorRow: 0)
        XCTAssertNil(renderer.preedit, "empty text clears")
    }

    func testPreeditReplacesTheCursorWithACaret() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        var grid = KoreTerminalGrid(cols: 6, rows: 1)
        grid.cursor = KoreGridCursor(col: 1, row: 0, shape: .block)
        renderer.update(grid: grid)
        let target = try OffscreenTarget(renderer: renderer, cols: 6, rows: 1)
        let cellWidth = Int(renderer.metrics.cellWidth)
        let middle = Int(renderer.metrics.cellHeight) / 2
        let cursor = bgra(renderer.theme.cursorColor)
        let background = bgra(grid.defaultBackground)

        let before = try target.render(renderer)
        XCTAssertEqual(pixel(before, target: target, x: cellWidth + 1, y: 1), cursor, "block cursor underlay")

        renderer.setPreedit(text: "  ", cursorCol: 1, cursorRow: 0)
        let shown = try target.render(renderer)
        XCTAssertEqual(pixel(shown, target: target, x: cellWidth + 1, y: 1), background, "no block cursor underlay")
        // The caret is a bar after the preedit (cols 1-2), at col 3.
        XCTAssertEqual(pixel(shown, target: target, x: cellWidth * 3, y: middle), cursor, "caret")
        XCTAssertEqual(pixel(shown, target: target, x: cellWidth * 3 + 3, y: middle), background, "caret is a thin bar")
        let cursorPixels = stride(from: 0, to: shown.count, by: 4).filter { Array(shown[$0..<($0 + 4)]) == cursor }.count
        XCTAssertEqual(cursorPixels, 3 * Int(renderer.metrics.cellHeight), "only the caret uses the cursor colour")

        renderer.clearPreedit()
        XCTAssertEqual(try target.render(renderer), before, "cursor restored")
    }

    func testSnapshotIdentityIsCheapForTrackedGrids() {
        var grid = KoreTerminalGrid(cols: 4, rows: 2)
        var other = grid
        other[0, 0] = KoreCell(text: "x")
        XCTAssertTrue(grid.isSameSnapshot(as: grid))
        XCTAssertFalse(grid.isSameSnapshot(as: other), "untracked grids compare contents")
        grid.sourceID = 3
        grid.generation = 5
        other.sourceID = 3
        other.generation = 5
        XCTAssertTrue(grid.isSameSnapshot(as: other), "tracked grids compare (sourceID, generation) only")
        other.generation = 6
        XCTAssertFalse(grid.isSameSnapshot(as: other))
        XCTAssertTrue(other.directlyFollows(grid))
        other.sourceID = 4
        XCTAssertFalse(grid.isSameSnapshot(as: other))
        XCTAssertFalse(other.directlyFollows(grid))
    }

    /// SwiftUI may coalesce grid updates: A (dirty [3]) is never handed to the
    /// renderer, only B (dirty [7] relative to A). Row 3 must still be drawn.
    func testCoalescedUpdateStillRebuildsRowsFromSkippedGrid() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        var base = KoreSampleGrid.make(cols: 20, rows: 10)
        base.sourceID = 1
        base.generation = 1
        var a = base
        a.generation = 2
        a[3, 0] = KoreCell(text: "@", style: KoreANSIStyle(background: KoreANSIColor(red: 1, green: 0, blue: 0)))
        a.dirtyRows = IndexSet([3])
        var b = a
        b.generation = 3
        b[7, 0] = KoreCell(text: "&")
        b.dirtyRows = IndexSet([7])

        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        renderer.update(grid: base)
        renderer.update(grid: b)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([3, 7]))

        let fresh = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        fresh.update(grid: b)
        let target = try OffscreenTarget(renderer: renderer, cols: 20, rows: 10)
        XCTAssertEqual(try target.render(renderer), try target.render(fresh), "row 3 matches a full render of B")
    }

    /// Checks that every glyph instance points at the atlas entry its cell
    /// currently maps to.
    private func assertGlyphsMatchAtlas(_ renderer: KoreMetalRenderer, _ grid: KoreTerminalGrid,
                                        file: StaticString = #filePath, line: UInt = #line) {
        let resets = renderer.atlas.resetCount
        for row in 0..<grid.rows {
            for col in 0..<grid.cols {
                let cell = grid[row, col]
                guard cell.width > 0 else { continue }
                let span = min(Int(cell.width), grid.cols - col)
                let key = KoreGlyphKey(text: cell.text, variant: KoreFontVariant(style: cell.style), span: UInt8(span))
                let entry = renderer.atlas.glyph(for: key)
                let instance = renderer.builder.glyphs[row * grid.cols + col]
                XCTAssertEqual(instance.isEmpty ? nil : instance.atlasOrigin, entry?.atlasOrigin,
                               "stale glyph at \(row),\(col)", file: file, line: line)
            }
        }
        XCTAssertEqual(renderer.atlas.resetCount, resets, "verification lookups were all cache hits", file: file, line: line)
    }

    /// Preedit glyphs are added to the atlas at encode time. When that
    /// resets the atlas, the grid rows must be rebuilt against it.
    func testAtlasResetFromPreeditGlyphsRebuildsGridRows() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let limits = KoreMetalRenderer.AtlasLimits(initialSize: 128, maxSize: 128, maxColorSize: 64)
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2, atlasLimits: limits)
        var grid = KoreTerminalGrid(cols: 10, rows: 2)
        for col in 0..<10 { grid[0, col] = KoreCell(text: String(UnicodeScalar(UInt8(65 + col)))) }
        grid.cursor.visible = false
        renderer.update(grid: grid)
        let target = try OffscreenTarget(renderer: renderer, cols: 10, rows: 2)
        _ = try target.render(renderer)

        var scalar = 0x4E00
        var resetSeen = false
        for _ in 0..<200 {
            let text = (0..<4).map { _ -> String in
                defer { scalar += 1 }
                return String(UnicodeScalar(UInt32(scalar))!)
            }.joined()
            renderer.setPreedit(text: text, cursorCol: 0, cursorRow: 1)
            let resets = renderer.atlas.resetCount
            let pixels = try target.render(renderer)
            guard renderer.atlas.resetCount != resets else { continue }
            resetSeen = true
            XCTAssertEqual(renderer.lastUploadedRows, IndexSet(0..<2), "every row re-uploaded after the reset")
            assertGlyphsMatchAtlas(renderer, grid)
            let fresh = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
            fresh.update(grid: grid)
            fresh.setPreedit(text: text, cursorCol: 0, cursorRow: 1)
            XCTAssertEqual(pixels, try target.render(fresh), "matches a fresh render with the same preedit")
            break
        }
        XCTAssertTrue(resetSeen, "the small atlas reset")
        XCTAssertEqual(renderer.grid, grid)
    }

    func testAtlasResetDuringIncrementalUpdateRebuildsAndUploadsEveryRow() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let limits = KoreMetalRenderer.AtlasLimits(initialSize: 128, maxSize: 128, maxColorSize: 64)
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2, atlasLimits: limits)
        var grid = KoreTerminalGrid(cols: 10, rows: 4)
        for col in 0..<10 {
            grid[0, col] = KoreCell(text: String(UnicodeScalar(UInt8(65 + col))))
            grid[1, col] = KoreCell(text: String(UnicodeScalar(UInt8(97 + col))))
        }
        grid.sourceID = 1
        grid.generation = 1
        renderer.update(grid: grid)
        let target = try OffscreenTarget(renderer: renderer, cols: 10, rows: 4)
        for _ in 0..<KoreMetalRenderer.maxFramesInFlight { _ = try target.render(renderer) }

        // Replace row 3 with new CJK glyphs until the atlas has to reset
        // in the middle of a single-row update.
        var scalar = 0x4E00
        var resetSeen = false
        for _ in 0..<40 {
            let resets = renderer.atlas.resetCount
            for col in stride(from: 0, to: 10, by: 2) {
                grid[3, col] = KoreCell(text: String(UnicodeScalar(UInt32(scalar))!), width: 2)
                grid[3, col + 1] = KoreCell(text: "", width: 0)
                scalar += 1
            }
            grid.generation += 1
            grid.dirtyRows = IndexSet([3])
            renderer.update(grid: grid)
            if renderer.atlas.resetCount != resets { resetSeen = true; break }
            XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([3]))
            for _ in 0..<KoreMetalRenderer.maxFramesInFlight { _ = try target.render(renderer) }
        }
        XCTAssertTrue(resetSeen, "the small atlas filled up")
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet(0..<4), "a reset rebuilds rows outside the hint")
        assertGlyphsMatchAtlas(renderer, grid)

        var pixels: [UInt8] = []
        for _ in 0..<KoreMetalRenderer.maxFramesInFlight {
            pixels = try target.render(renderer)
            XCTAssertEqual(renderer.lastUploadedRows, IndexSet(0..<4), "every in-flight slot receives every row")
        }
        _ = try target.render(renderer)
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet())

        let fresh = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2, atlasLimits: limits)
        fresh.update(grid: grid)
        XCTAssertEqual(pixels, try target.render(fresh), "matches a renderer that never reset")
    }

    func testResizeRebuildsAndUploadsEveryRowToEverySlot() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        var small = KoreSampleGrid.make(cols: 20, rows: 4)
        small.sourceID = 1
        small.generation = 1
        renderer.update(grid: small)
        let smallTarget = try OffscreenTarget(renderer: renderer, cols: 20, rows: 4)
        for _ in 0..<KoreMetalRenderer.maxFramesInFlight { _ = try smallTarget.render(renderer) }

        // A consecutive generation with a narrow hint still rebuilds all
        // rows when the size changes.
        var large = KoreSampleGrid.make(cols: 32, rows: 9)
        large.sourceID = 1
        large.generation = 2
        large.dirtyRows = IndexSet([0])
        renderer.update(grid: large)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet(0..<9))
        XCTAssertEqual(renderer.builder.glyphs.count, 32 * 9)

        let target = try OffscreenTarget(renderer: renderer, cols: 32, rows: 9)
        var pixels: [UInt8] = []
        for _ in 0..<KoreMetalRenderer.maxFramesInFlight {
            pixels = try target.render(renderer)
            XCTAssertEqual(renderer.lastUploadedRows, IndexSet(0..<9))
        }
        let fresh = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        fresh.update(grid: large)
        XCTAssertEqual(pixels, try target.render(fresh), "resized buffers hold the whole larger grid")

        // Shrinking back works the same way.
        small.generation = 3
        renderer.update(grid: small)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet(0..<4))
        for _ in 0..<KoreMetalRenderer.maxFramesInFlight {
            pixels = try smallTarget.render(renderer)
            XCTAssertEqual(renderer.lastUploadedRows, IndexSet(0..<4))
        }
        let freshSmall = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        freshSmall.update(grid: small)
        XCTAssertEqual(pixels, try smallTarget.render(freshSmall))
    }

    func testFontAndScaleChangesRebuildAndUploadEveryRow() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        let grid = KoreSampleGrid.make(cols: 24, rows: 6)
        renderer.update(grid: grid)
        let before = try OffscreenTarget(renderer: renderer, cols: 24, rows: 6)
        for _ in 0..<KoreMetalRenderer.maxFramesInFlight { _ = try before.render(renderer) }

        renderer.setFont(name: nil, size: 13, scale: 2)
        _ = try before.render(renderer)
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet(), "unchanged font is a no-op")

        for (size, scale) in [(CGFloat(17), CGFloat(2)), (CGFloat(17), CGFloat(1))] {
            let oldMetrics = renderer.metrics
            renderer.setFont(name: nil, size: size, scale: scale)
            XCTAssertNotEqual(renderer.metrics, oldMetrics)
            XCTAssertEqual(renderer.lastRebuiltRows, IndexSet(0..<6))
            let target = try OffscreenTarget(renderer: renderer, cols: 24, rows: 6)
            var pixels: [UInt8] = []
            for _ in 0..<KoreMetalRenderer.maxFramesInFlight {
                pixels = try target.render(renderer)
                XCTAssertEqual(renderer.lastUploadedRows, IndexSet(0..<6), "\(size)pt @\(scale)x")
            }
            let fresh = try KoreMetalRenderer(device: device, fontSize: size, scale: scale)
            fresh.update(grid: grid)
            XCTAssertEqual(pixels, try target.render(fresh), "\(size)pt @\(scale)x matches a fresh renderer")
        }
    }

    func testUnplaceableGlyphOnScreenDoesNotResetAtlasEachUpdate() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let limits = KoreMetalRenderer.AtlasLimits(initialSize: 32, maxSize: 32, maxColorSize: 32)
        let renderer = try KoreMetalRenderer(device: device, fontSize: 40, scale: 2, atlasLimits: limits)
        var grid = KoreTerminalGrid(cols: 4, rows: 2)
        grid[0, 0] = KoreCell(text: "M")
        grid[0, 1] = KoreCell(text: ".")
        grid.sourceID = 1
        grid.generation = 1
        renderer.update(grid: grid)
        grid[1, 0] = KoreCell(text: ".")
        grid.generation = 2
        grid.dirtyRows = IndexSet([0, 1])
        renderer.update(grid: grid)
        XCTAssertEqual(renderer.atlas.resetCount, 0)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([0, 1]))
        assertGlyphsMatchAtlas(renderer, grid)
    }

    /// A screen with more distinct glyphs than a full atlas holds resets on
    /// every rebuild pass. After the last pass no instance may point at a
    /// slot emptied by a reset: each one is either blank or the atlas entry
    /// its cell maps to now.
    func testAtlasOverflowAfterAllRebuildPassesDrawsBlanksNotStaleGlyphs() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let limits = KoreMetalRenderer.AtlasLimits(initialSize: 64, maxSize: 64, maxColorSize: 32)
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2, atlasLimits: limits)
        var grid = KoreTerminalGrid(cols: 20, rows: 3)
        var scalar = 0x4E00
        for row in 0..<grid.rows {
            for col in stride(from: 0, to: grid.cols, by: 2) {
                grid[row, col] = KoreCell(text: String(UnicodeScalar(UInt32(scalar))!), width: 2)
                grid[row, col + 1] = KoreCell(text: "", width: 0)
                scalar += 1
            }
        }
        renderer.update(grid: grid)
        XCTAssertGreaterThan(renderer.atlas.resetCount, KoreMetalRenderer.maxAtlasRebuilds,
                             "every pass overflowed the small atlas")
        XCTAssertTrue(renderer.lastUpdateDroppedGlyphs)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet(0..<3))

        var drawn = 0, blank = 0
        for row in 0..<grid.rows {
            for col in stride(from: 0, to: grid.cols, by: 2) {
                let cell = grid[row, col]
                let key = KoreGlyphKey(text: cell.text, variant: KoreFontVariant(style: cell.style), span: 2)
                let instance = renderer.builder.glyphs[row * grid.cols + col]
                let cached = renderer.atlas.cachedGlyph(for: key)
                XCTAssertEqual(instance.isEmpty ? nil : instance.atlasOrigin, cached?.atlasOrigin,
                               "stale glyph at \(row),\(col)")
                if instance.isEmpty { blank += 1 } else { drawn += 1 }
            }
        }
        XCTAssertGreaterThan(drawn, 0, "glyphs still in the atlas are drawn")
        XCTAssertGreaterThan(blank, 0, "glyphs that do not fit are blank")

        // A screen that fits again is drawn in full.
        var small = KoreTerminalGrid(cols: 20, rows: 3)
        small[0, 0] = KoreCell(text: "A")
        renderer.update(grid: small)
        XCTAssertFalse(renderer.lastUpdateDroppedGlyphs)
        assertGlyphsMatchAtlas(renderer, small)
    }

    func testRendersSampleGridOffscreen() throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw XCTSkip("no Metal device") }
        let renderer = try KoreMetalRenderer(device: device, fontSize: 13, scale: 2)
        var grid = KoreSampleGrid.make(cols: 60, rows: 14)
        renderer.update(grid: grid)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet(0..<14))
        renderer.selection = KoreGridSelection(start: KoreGridPoint(row: 0, col: 0), end: KoreGridPoint(row: 0, col: 5))

        let target = try OffscreenTarget(renderer: renderer, cols: 60, rows: 14)
        let width = target.width
        let height = target.height
        func render() throws -> [UInt8] { try target.render(renderer) }

        let first = try render()
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet(0..<14))
        if let path = ProcessInfo.processInfo.environment["KORE_RENDER_SNAPSHOT"] {
            try writePNG(first, width: width, height: height, to: URL(fileURLWithPath: path))
        }
        let background = KoreColorResolver.rgba(grid.defaultBackground)
        // BGRA: the bottom-right corner is empty and shows the clear colour.
        let last = (width * height - 1) * 4
        XCTAssertEqual(Int(first[last + 2]), Int(background.x), accuracy: 1)
        XCTAssertEqual(Int(first[last + 1]), Int(background.y), accuracy: 1)
        let distinct = Set(stride(from: 0, to: first.count, by: 4 * 7).map { first[$0] })
        XCTAssertGreaterThan(distinct.count, 20, "text, colours and decorations produced varied pixels")

        // Only the edited row is rebuilt and uploaded.
        grid[5, 0] = KoreCell(text: "#")
        grid.dirtyRows = IndexSet([5])
        renderer.update(grid: grid)
        XCTAssertEqual(renderer.lastRebuiltRows, IndexSet([5]))
        // Slots 1 and 2 have never been filled, so they take every row once.
        _ = try render()
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet(0..<14))
        _ = try render()
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet(0..<14))
        // Back on slot 0, which only lacks the edited row.
        let edited = try render()
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet([5]))
        XCTAssertNotEqual(edited, first)
        // Slots 1 and 2 were filled after the edit, so they are current.
        _ = try render()
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet())
        _ = try render()
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet())

        // A later edit reaches each slot exactly once.
        grid[7, 1] = KoreCell(text: "%")
        grid.dirtyRows = IndexSet([7])
        renderer.update(grid: grid)
        for _ in 0..<3 {
            _ = try render()
            XCTAssertEqual(renderer.lastUploadedRows, IndexSet([7]))
        }
        _ = try render()
        XCTAssertEqual(renderer.lastUploadedRows, IndexSet())
    }
}
#endif

#if canImport(MetalKit) && canImport(AppKit) && canImport(CoreText)
import AppKit
import MetalKit

final class TerminalMTKViewTests: XCTestCase {
    private func makeView() throws -> KoreTerminalMTKView {
        guard MTLCreateSystemDefaultDevice() != nil else { throw XCTSkip("no Metal device") }
        return try XCTUnwrap(KoreTerminalMTKView(fontSize: 13))
    }

    func testOpaqueBackgroundSwitchesTheLayerAndRenderer() throws {
        let view = try makeView()
        XCTAssertTrue(view.drawsOpaqueBackground)
        XCTAssertEqual(view.layer?.isOpaque, true)
        XCTAssertTrue(view.renderer.isOpaque)

        view.drawsOpaqueBackground = false
        XCTAssertEqual(view.layer?.isOpaque, false)
        XCTAssertTrue(view.layer is CAMetalLayer)
        XCTAssertFalse(view.renderer.isOpaque)

        view.drawsOpaqueBackground = true
        XCTAssertEqual(view.layer?.isOpaque, true)
        XCTAssertTrue(view.renderer.isOpaque)
    }

    func testBlinkPhaseRestartsWhenCursorMovesOrItsRowChanges() throws {
        let view = try makeView()
        var grid = KoreTerminalGrid(cols: 10, rows: 4)
        grid.cursor = KoreGridCursor(col: 0, row: 1, blinking: true)
        grid.sourceID = 1
        grid.generation = 1
        view.grid = grid
        let first = try XCTUnwrap(view.blinkTimer, "blinking cursor starts the timer")

        // Output on another row keeps the current phase.
        view.renderer.blinkOn = false
        grid[3, 0] = KoreCell(text: "x")
        grid.generation += 1
        view.grid = grid
        XCTAssertFalse(view.renderer.blinkOn)
        XCTAssertTrue(view.blinkTimer === first)

        // Moving the cursor shows it and restarts the cycle.
        grid.cursor.col = 1
        grid.generation += 1
        view.grid = grid
        XCTAssertTrue(view.renderer.blinkOn)
        let second = try XCTUnwrap(view.blinkTimer)
        XCTAssertFalse(second === first)
        XCTAssertFalse(first.isValid)

        // So does new text on the cursor row with the cursor in place.
        view.renderer.blinkOn = false
        grid[1, 5] = KoreCell(text: "y")
        grid.generation += 1
        view.grid = grid
        XCTAssertTrue(view.renderer.blinkOn)
        XCTAssertFalse(view.blinkTimer === second)

        // A non-blinking cursor stops the timer.
        grid.cursor.blinking = false
        grid.generation += 1
        view.grid = grid
        XCTAssertNil(view.blinkTimer)
        XCTAssertTrue(view.renderer.blinkOn)
    }

    func testClearingGridDropsScreenAndStopsBlink() throws {
        let view = try makeView()
        var grid = KoreSampleGrid.make(cols: 10, rows: 4)
        grid.cursor.blinking = true
        view.grid = grid
        XCTAssertNotNil(view.blinkTimer)
        view.renderer.blinkOn = false

        view.grid = nil
        XCTAssertNil(view.renderer.grid)
        XCTAssertEqual(view.renderer.builder.cols * view.renderer.builder.rows, 0)
        XCTAssertNil(view.blinkTimer)
        XCTAssertTrue(view.renderer.blinkOn)

        // A later grid is rebuilt in full.
        view.grid = grid
        XCTAssertEqual(view.renderer.lastRebuiltRows, IndexSet(0..<4))
    }

    func testFontNameAndSizeChangeTogetherRebuildOnce() throws {
        let view = try makeView()
        view.grid = KoreSampleGrid.make(cols: 10, rows: 4)
        let before = view.renderer.fontChangeCount
        view.setFont(name: "Menlo", size: 17)
        XCTAssertEqual(view.renderer.fontChangeCount, before + 1)
        XCTAssertEqual(view.fontName, "Menlo")
        XCTAssertEqual(view.fontSize, 17)
        XCTAssertEqual(view.renderer.font.pointSize, 17)
        view.setFont(name: "Menlo", size: 17)
        XCTAssertEqual(view.renderer.fontChangeCount, before + 1, "unchanged font is a no-op")
        // Single property setters still apply.
        view.fontSize = 15
        XCTAssertEqual(view.renderer.font.pointSize, 15)
    }

    func testPreeditForwardsToRendererWithoutRebuildingRows() throws {
        let view = try makeView()
        view.grid = KoreSampleGrid.make(cols: 10, rows: 4)
        let rebuilt = view.renderer.lastRebuiltRows
        let preedit = KorePreedit(text: "中文", cursorCol: 2, cursorRow: 1, caret: 1)
        view.preedit = preedit
        XCTAssertEqual(view.renderer.preedit, preedit)
        XCTAssertEqual(view.renderer.lastRebuiltRows, rebuilt)
        view.preedit = KorePreedit(text: "", cursorCol: 0, cursorRow: 0)
        XCTAssertNil(view.preedit, "empty text is stored as nil")
        XCTAssertNil(view.renderer.preedit)
        view.preedit = preedit
        view.preedit = nil
        XCTAssertNil(view.renderer.preedit)
    }

    func testBackingScaleIsNeverZeroOffWindow() throws {
        let view = try makeView()
        XCTAssertNil(view.window)
        XCTAssertGreaterThanOrEqual(view.backingScale, 1)
    }

    func testLayoutChangesAreDeliveredAsynchronouslyAndCoalesced() throws {
        let view = try makeView()
        var delivered: [KoreTerminalLayout] = []
        view.onLayoutChange = { delivered.append($0) }

        view.setFrameSize(NSSize(width: 300, height: 200))
        view.setFrameSize(NSSize(width: 500, height: 320))
        XCTAssertTrue(delivered.isEmpty, "never called from inside a setter or layout pass")
        let latest = try XCTUnwrap(view.layout)

        let drained = expectation(description: "main queue drained")
        DispatchQueue.main.async { drained.fulfill() }
        wait(for: [drained], timeout: 2)
        XCTAssertEqual(delivered, [latest], "one call with the latest layout")

        // Back and forth within one turn ends where it started: no call.
        view.setFrameSize(NSSize(width: 300, height: 200))
        view.setFrameSize(NSSize(width: 500, height: 320))
        let drainedAgain = expectation(description: "main queue drained again")
        DispatchQueue.main.async { drainedAgain.fulfill() }
        wait(for: [drainedAgain], timeout: 2)
        XCTAssertEqual(delivered.count, 1, "an unchanged layout is not reported again")
    }

    func testHoveredLinkAndFindHighlightOverlays() throws {
        let grid = KoreTerminalGrid(cols: 20, rows: 4)
        let metrics = KoreCellMetrics(cellWidth: 16, cellHeight: 32, baseline: 24,
                                      underlineY: 27, strikethroughY: 16, strokeThickness: 2, scale: 2)
        let link = KoreHoveredLink(row: 1, cols: 2..<10, url: URL(string: "https://example.com")!)
        let linkRects = KoreOverlayBuilder.hoveredLink(link, grid: grid, metrics: metrics, theme: .standard)
        XCTAssertEqual(linkRects.count, 1)
        XCTAssertEqual(linkRects[0].origin.x, 32)
        XCTAssertEqual(linkRects[0].size.x, 128)

        let highlights = [
            KoreFindHighlight(row: 0, cols: 0..<4, isCurrent: false),
            KoreFindHighlight(row: 2, cols: 5..<9, isCurrent: true),
        ]
        let findRects = KoreOverlayBuilder.findHighlights(highlights, grid: grid, metrics: metrics, theme: .standard)
        XCTAssertEqual(findRects.count, 2)
        XCTAssertNotEqual(findRects[0].color, findRects[1].color)
    }
}
#endif
