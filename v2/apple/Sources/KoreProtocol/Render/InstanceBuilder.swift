import Foundation

/// Converts grid rows into GPU instances.
///
/// Every row owns a fixed range of slots in each instance array (one
/// background and one glyph per cell, `decorationsPerCell` decoration rects
/// per cell). Unused slots hold empty instances that rasterize to nothing. The
/// fixed layout lets the renderer rebuild and re-upload a single row without
/// shifting any other row's data.
public final class KoreInstanceBuilder {
    /// Worst case per cell: double underline (2) + strikethrough + overline.
    public static let decorationsPerCell = 4

    public private(set) var cols = 0
    public private(set) var rows = 0
    public var metrics: KoreCellMetrics

    public private(set) var backgrounds: [KoreRectInstance] = []
    public private(set) var glyphs: [KoreGlyphInstance] = []
    public private(set) var decorations: [KoreRectInstance] = []
    /// Decoration rects actually used by each row (the rest are empty).
    public private(set) var decorationCounts: [Int] = []

    public init(metrics: KoreCellMetrics) {
        self.metrics = metrics
    }

    public var decorationSlotsPerRow: Int { cols * Self.decorationsPerCell }
    public var totalDecorations: Int { decorationCounts.reduce(0, +) }

    /// Reallocates storage for a new grid size, discarding all rows.
    public func resize(cols: Int, rows: Int) {
        let cols = max(0, cols)
        let rows = max(0, rows)
        self.cols = cols
        self.rows = rows
        backgrounds = Array(repeating: .empty, count: cols * rows)
        glyphs = Array(repeating: .empty, count: cols * rows)
        decorations = Array(repeating: .empty, count: cols * rows * Self.decorationsPerCell)
        decorationCounts = Array(repeating: 0, count: rows)
    }

    /// Rebuilds `rowSet` (or every row when `nil`) and returns the rows touched.
    @discardableResult
    public func build(_ grid: KoreTerminalGrid, rows rowSet: IndexSet? = nil, glyphs source: KoreGlyphSource) -> IndexSet {
        if grid.cols != cols || grid.rows != rows {
            resize(cols: grid.cols, rows: grid.rows)
        }
        let all = IndexSet(integersIn: 0..<rows)
        let targets = rowSet.map { $0.intersection(all) } ?? all
        for row in targets {
            buildRow(row, grid: grid, glyphs: source)
        }
        return targets
    }

    public func buildRow(_ row: Int, grid: KoreTerminalGrid, glyphs source: KoreGlyphSource) {
        precondition(grid.cols == cols && grid.rows == rows, "builder not sized for grid")
        let base = row * cols
        let decorationBase = row * decorationSlotsPerRow
        let cellWidth = metrics.cellWidth
        let cellHeight = metrics.cellHeight
        let top = Float(row) * cellHeight
        var decorationCount = 0
        var run = DecorationRun()

        func flushRun() {
            guard run.span > 0 else { return }
            run.emit(into: &decorations, base: decorationBase, count: &decorationCount,
                     top: top, metrics: metrics, limit: decorationSlotsPerRow)
            run = DecorationRun()
        }

        grid.cells.withUnsafeBufferPointer { cells in
            // `cells` is public, so it may hold fewer than `cols * rows`
            // entries; cells past its end draw as blanks.
            let available = cells.count
            var col = 0
            while col < cols {
                let slot = base + col
                let cell = slot < available ? cells[slot] : KoreCell.blank
                // A wide character skips its trailing width-0 spacer below,
                // so a width-0 cell reached here is an orphan. Draw nothing
                // and end the decoration run, so the next cell does not
                // extend a run that started before the gap.
                guard cell.width > 0 else {
                    flushRun()
                    backgrounds[slot] = .empty
                    glyphs[slot] = .empty
                    col += 1
                    continue
                }
                let span = min(Int(cell.width), cols - col)
                let colors = KoreColorResolver.resolve(cell.style,
                                                      defaultForeground: grid.defaultForeground,
                                                      defaultBackground: grid.defaultBackground)
                let left = Float(col) * cellWidth
                let width = Float(span) * cellWidth

                backgrounds[slot] = colors.hasBackground
                    ? KoreRectInstance(origin: SIMD2(left, top), size: SIMD2(width, cellHeight), color: colors.background)
                    : .empty

                if let entry = source.glyph(for: KoreGlyphKey(text: cell.text, variant: KoreFontVariant(style: cell.style), span: UInt8(span))) {
                    glyphs[slot] = KoreGlyphInstance(
                        atlasOrigin: entry.atlasOrigin, atlasSize: entry.size, offset: entry.offset,
                        cell: SIMD2(UInt16(clamping: col), UInt16(clamping: row)),
                        color: colors.foreground,
                        flags: entry.isColor ? KoreGlyphInstance.colorGlyphFlag : 0
                    )
                } else {
                    glyphs[slot] = .empty
                }
                for extra in 1..<max(1, span) {
                    backgrounds[slot + extra] = .empty
                    glyphs[slot + extra] = .empty
                }

                let decoration = DecorationKey(style: cell.style, colors: colors)
                if decoration != run.key || run.span == 0 {
                    flushRun()
                    run = DecorationRun(key: decoration, startX: left, span: 0)
                }
                run.span += span
                col += span
            }
        }
        flushRun()
        for index in decorationCount..<decorationSlotsPerRow {
            decorations[decorationBase + index] = .empty
        }
        decorationCounts[row] = decorationCount
    }
}

/// Decoration attributes shared by a horizontal run of cells, so adjacent
/// underlined cells become one rect and curly/dotted patterns stay continuous.
private struct DecorationKey: Equatable {
    var underline: Int
    var strikethrough: Bool
    var overline: Bool
    var underlineColor: SIMD4<UInt8>
    var lineColor: SIMD4<UInt8>

    init() {
        underline = 0
        strikethrough = false
        overline = false
        underlineColor = .zero
        lineColor = .zero
    }

    init(style: KoreANSIStyle, colors: KoreResolvedCellColors) {
        underline = style.underline ? max(1, style.underlineStyle) : 0
        strikethrough = style.strikethrough
        overline = style.overline
        underlineColor = underline > 0 ? colors.decoration : .zero
        lineColor = (strikethrough || overline) ? colors.foreground : .zero
    }

    var isEmpty: Bool { underline == 0 && !strikethrough && !overline }
}

private struct DecorationRun {
    var key = DecorationKey()
    var startX: Float = 0
    var span = 0

    func emit(into decorations: inout [KoreRectInstance], base: Int, count: inout Int,
              top: Float, metrics: KoreCellMetrics, limit: Int) {
        guard !key.isEmpty else { return }
        let width = Float(span) * metrics.cellWidth
        let t = metrics.strokeThickness
        func add(_ y: Float, _ height: Float, _ color: SIMD4<UInt8>, _ mode: KoreRectMode = .solid) {
            guard count < limit else { return }
            decorations[base + count] = KoreRectInstance(origin: SIMD2(startX, top + y), size: SIMD2(width, height),
                                                         color: color, mode: mode)
            count += 1
        }
        let underlineY = metrics.underlineY
        let maxY = metrics.cellHeight
        switch key.underline {
        case 0:
            break
        case 2:
            let gap = max(1, t)
            let first = min(underlineY, maxY - t * 2 - gap)
            add(first, t, key.underlineColor)
            add(first + t + gap, t, key.underlineColor)
        case 3:
            // The wave needs vertical room; the shader draws a `t`-thick
            // sine inside this band.
            let band = max(t * 3, (metrics.cellHeight * 0.12).rounded())
            add(min(underlineY - t, maxY - band), band, key.underlineColor, .curly)
        case 4:
            add(underlineY, t, key.underlineColor, .dotted)
        case 5:
            add(underlineY, t, key.underlineColor, .dashed)
        default:
            add(underlineY, t, key.underlineColor)
        }
        if key.strikethrough { add(metrics.strikethroughY, t, key.lineColor) }
        if key.overline { add(0, t, key.lineColor) }
    }
}

// MARK: - Per-frame overlays

/// Cursor geometry for one frame.
public struct KoreCursorInstances: Equatable {
    /// Drawn before text (focused block).
    public var underlay: [KoreRectInstance] = []
    /// Drawn after text (bar, underline, hollow block).
    public var overlay: [KoreRectInstance] = []
    /// Set when a focused block covers a cell, so the text pass can recolour
    /// that cell's glyph.
    public var blockCell: SIMD2<UInt16>?
    public var blockIsWide = false
    public var textColor: SIMD4<UInt8> = .zero

    public init() {}
}

public enum KoreOverlayBuilder {
    /// One rect per selected row span.
    public static func selection(_ selection: KoreGridSelection?, grid: KoreTerminalGrid,
                                 metrics: KoreCellMetrics, theme: KoreRenderTheme) -> [KoreRectInstance] {
        guard let selection, grid.cols > 0, grid.rows > 0 else { return [] }
        let color = KoreColorResolver.rgba(theme.selectionColor, alpha: theme.selectionOpacity)
        let firstRow = max(0, min(selection.start.row, selection.end.row))
        let lastRow = min(grid.rows - 1, max(selection.start.row, selection.end.row))
        guard firstRow <= lastRow else { return [] }
        var rects: [KoreRectInstance] = []
        rects.reserveCapacity(lastRow - firstRow + 1)
        for row in firstRow...lastRow {
            guard var columns = selection.columns(inRow: row, cols: grid.cols) else { continue }
            // Extend over the trailing half of a wide character so the
            // highlight never splits a glyph.
            if columns.upperBound < grid.cols, grid[row, columns.upperBound].width == 0,
               grid[row, columns.upperBound - 1].width == 2 {
                columns = columns.lowerBound..<(columns.upperBound + 1)
            }
            if columns.lowerBound > 0, grid[row, columns.lowerBound].width == 0 {
                columns = (columns.lowerBound - 1)..<columns.upperBound
            }
            rects.append(KoreRectInstance(
                origin: SIMD2(Float(columns.lowerBound) * metrics.cellWidth, Float(row) * metrics.cellHeight),
                size: SIMD2(Float(columns.count) * metrics.cellWidth, metrics.cellHeight),
                color: color
            ))
        }
        return rects
    }

    /// Underlay rects for search matches in the visible grid.
    public static func findHighlights(_ highlights: [KoreFindHighlight], grid: KoreTerminalGrid,
                                      metrics: KoreCellMetrics, theme: KoreRenderTheme) -> [KoreRectInstance] {
        guard !highlights.isEmpty, grid.cols > 0, grid.rows > 0 else { return [] }
        let otherColor = KoreColorResolver.rgba(KoreANSIColor(red: 0.95, green: 0.78, blue: 0.22), alpha: 0.34)
        let currentColor = KoreColorResolver.rgba(KoreANSIColor(red: 1.0, green: 0.56, blue: 0.14), alpha: 0.62)
        var rects: [KoreRectInstance] = []
        rects.reserveCapacity(highlights.count)
        for item in highlights {
            guard item.row >= 0, item.row < grid.rows else { continue }
            let lo = max(0, item.cols.lowerBound)
            let hi = min(grid.cols, item.cols.upperBound)
            guard lo < hi else { continue }
            rects.append(KoreRectInstance(
                origin: SIMD2(Float(lo) * metrics.cellWidth, Float(item.row) * metrics.cellHeight),
                size: SIMD2(Float(hi - lo) * metrics.cellWidth, metrics.cellHeight),
                color: item.isCurrent ? currentColor : otherColor
            ))
        }
        return rects
    }

    /// Crisp underline overlay for a hovered OSC 8 or detected hyperlink.
    public static func hoveredLink(_ link: KoreHoveredLink?, grid: KoreTerminalGrid,
                                   metrics: KoreCellMetrics, theme: KoreRenderTheme) -> [KoreRectInstance] {
        guard let link, grid.cols > 0, grid.rows > 0,
              link.row >= 0, link.row < grid.rows else { return [] }
        let lo = max(0, link.cols.lowerBound)
        let hi = min(grid.cols, link.cols.upperBound)
        guard lo < hi else { return [] }
        let color = KoreColorResolver.rgba(theme.cursorColor, alpha: 0.92)
        let thickness = max(metrics.strokeThickness, max(1, (metrics.scale * 1.25).rounded()))
        let y = min(Float(link.row) * metrics.cellHeight + metrics.underlineY,
                    Float(link.row + 1) * metrics.cellHeight - thickness)
        return [KoreRectInstance(
            origin: SIMD2(Float(lo) * metrics.cellWidth, y),
            size: SIMD2(Float(hi - lo) * metrics.cellWidth, thickness),
            color: color
        )]
    }

    /// - Parameters:
    ///   - focused: unfocused terminals draw a block cursor as a hollow box.
    ///   - blinkOn: `false` hides a blinking cursor for this frame.
    public static func cursor(for grid: KoreTerminalGrid, metrics: KoreCellMetrics, theme: KoreRenderTheme,
                              focused: Bool, blinkOn: Bool = true) -> KoreCursorInstances {
        var result = KoreCursorInstances()
        let cursor = grid.cursor
        guard cursor.visible, blinkOn || !cursor.blinking,
              cursor.row >= 0, cursor.row < grid.rows, cursor.col >= 0, cursor.col < grid.cols else { return result }
        var col = cursor.col
        // A cursor reported on a spacer belongs to the wide character before it.
        if grid[cursor.row, col].width == 0, col > 0, grid[cursor.row, col - 1].width == 2 { col -= 1 }
        let cell = grid[cursor.row, col]
        let wide = cell.width == 2 && col + 1 < grid.cols
        let x = Float(col) * metrics.cellWidth
        let y = Float(cursor.row) * metrics.cellHeight
        let width = metrics.cellWidth * (wide ? 2 : 1)
        let height = metrics.cellHeight
        let color = KoreColorResolver.rgba(theme.cursorColor)
        let stroke = max(1, (metrics.scale).rounded())

        switch cursor.shape {
        case .block where focused:
            result.underlay.append(KoreRectInstance(origin: SIMD2(x, y), size: SIMD2(width, height), color: color))
            result.blockCell = SIMD2(UInt16(clamping: col), UInt16(clamping: cursor.row))
            result.blockIsWide = wide
            if let text = theme.cursorTextColor {
                result.textColor = KoreColorResolver.rgba(text)
            } else {
                result.textColor = KoreColorResolver.resolve(cell.style, defaultForeground: grid.defaultForeground,
                                                             defaultBackground: grid.defaultBackground).background
            }
        case .block:
            result.overlay = [
                KoreRectInstance(origin: SIMD2(x, y), size: SIMD2(width, stroke), color: color),
                KoreRectInstance(origin: SIMD2(x, y + height - stroke), size: SIMD2(width, stroke), color: color),
                KoreRectInstance(origin: SIMD2(x, y + stroke), size: SIMD2(stroke, height - stroke * 2), color: color),
                KoreRectInstance(origin: SIMD2(x + width - stroke, y + stroke), size: SIMD2(stroke, height - stroke * 2), color: color),
            ]
        case .underline:
            let thickness = max(2, (metrics.scale * 2).rounded())
            result.overlay.append(KoreRectInstance(origin: SIMD2(x, y + height - thickness),
                                                   size: SIMD2(width, thickness), color: color))
        case .bar:
            let thickness = max(2, (metrics.scale * 1.5).rounded())
            result.overlay.append(KoreRectInstance(origin: SIMD2(x, y), size: SIMD2(thickness, height), color: color))
        }
        return result
    }

    /// Lays preedit characters out on one row of a `cols`-wide grid.
    ///
    /// Each Character takes the widest of its scalars' cell widths, clamped
    /// to 1...2. A preedit that would run past the last column starts
    /// further left so it fits (never before column 0); one wider than the
    /// grid is clipped at the right edge, and a wide character is dropped
    /// rather than split.
    public static func preeditLayout(_ preedit: KorePreedit, cols: Int) -> [KorePreeditCell] {
        guard cols > 0, !preedit.text.isEmpty else { return [] }
        let characters = preedit.text.map { character -> (text: String, span: Int) in
            let width = character.unicodeScalars.map { KoreANSIParser.cellWidth(of: $0) }.max() ?? 1
            return (String(character), min(2, max(1, width)))
        }
        let total = characters.reduce(0) { $0 + $1.span }
        var start = min(max(0, preedit.cursorCol), cols - 1)
        if start + total > cols { start = max(0, cols - total) }
        var cells: [KorePreeditCell] = []
        var col = start
        for character in characters {
            guard col + character.span <= cols else { break }
            cells.append(KorePreeditCell(text: character.text, col: col, span: character.span))
            col += character.span
        }
        return cells
    }

    /// Instances that draw `preedit` over `grid`: an opaque default-
    /// background rect per cell, the glyphs in the default foreground, and
    /// an underline across the span plus a bar caret as decorations.
    /// Empty when there is no preedit or its row is outside the grid.
    public static func preedit(_ preedit: KorePreedit?, grid: KoreTerminalGrid, metrics: KoreCellMetrics,
                               theme: KoreRenderTheme, glyphs source: KoreGlyphSource) -> KorePreeditInstances {
        var result = KorePreeditInstances()
        guard let preedit, preedit.cursorRow >= 0, preedit.cursorRow < grid.rows else { return result }
        let cells = preeditLayout(preedit, cols: grid.cols)
        guard let first = cells.first, let last = cells.last else { return result }
        result.cells = cells
        let row = preedit.cursorRow
        let cellWidth = metrics.cellWidth
        let top = Float(row) * metrics.cellHeight
        let foreground = KoreColorResolver.rgba(grid.defaultForeground)
        let background = KoreColorResolver.rgba(grid.defaultBackground)
        for cell in cells {
            result.backgrounds.append(KoreRectInstance(origin: SIMD2(Float(cell.col) * cellWidth, top),
                                                       size: SIMD2(Float(cell.span) * cellWidth, metrics.cellHeight),
                                                       color: background))
            if let entry = source.glyph(for: KoreGlyphKey(text: cell.text, variant: [], span: UInt8(cell.span))) {
                result.glyphs.append(KoreGlyphInstance(
                    atlasOrigin: entry.atlasOrigin, atlasSize: entry.size, offset: entry.offset,
                    cell: SIMD2(UInt16(clamping: cell.col), UInt16(clamping: row)),
                    color: foreground,
                    flags: entry.isColor ? KoreGlyphInstance.colorGlyphFlag : 0
                ))
            }
        }
        let startX = Float(first.col) * cellWidth
        let endX = Float(last.col + last.span) * cellWidth
        result.decorations.append(KoreRectInstance(origin: SIMD2(startX, top + metrics.underlineY),
                                                   size: SIMD2(endX - startX, metrics.strokeThickness),
                                                   color: foreground))
        // The caret sits before the Character at `caret`; past the drawn
        // cells (or nil) it sits after the last one, inside the grid.
        let index = min(max(0, preedit.caret ?? cells.count), cells.count)
        let thickness = max(2, (metrics.scale * 1.5).rounded())
        var caretX = index < cells.count ? Float(cells[index].col) * cellWidth : endX
        caretX = max(0, min(caretX, Float(grid.cols) * cellWidth - thickness))
        result.decorations.append(KoreRectInstance(origin: SIMD2(caretX, top), size: SIMD2(thickness, metrics.cellHeight),
                                                   color: KoreColorResolver.rgba(theme.cursorColor)))
        return result
    }
}

/// One preedit Character placed on the grid.
public struct KorePreeditCell: Equatable, Sendable {
    public var text: String
    public var col: Int
    /// Cells covered: 1, or 2 for wide characters.
    public var span: Int

    public init(text: String, col: Int, span: Int) {
        self.text = text
        self.col = col
        self.span = span
    }
}

/// Preedit geometry for one frame, drawn over every grid pass.
public struct KorePreeditInstances: Equatable {
    public var cells: [KorePreeditCell] = []
    /// Opaque default-background rects hiding the grid under the preedit.
    public var backgrounds: [KoreRectInstance] = []
    public var glyphs: [KoreGlyphInstance] = []
    /// The underline, then the caret.
    public var decorations: [KoreRectInstance] = []

    public init() {}

    /// True when nothing is drawn; the normal cursor shows then.
    public var isEmpty: Bool { cells.isEmpty }
}

// MARK: - Change tracking

public enum KoreGridDiff {
    /// Rows whose cells differ between two grids, or `nil` when the grids
    /// are not comparable row by row (size or default colours changed).
    public static func changedRows(from old: KoreTerminalGrid?, to new: KoreTerminalGrid) -> IndexSet? {
        guard let old, old.cols == new.cols, old.rows == new.rows,
              old.defaultForeground == new.defaultForeground,
              old.defaultBackground == new.defaultBackground else { return nil }
        var changed = IndexSet()
        for row in 0..<new.rows where old.row(row) != new.row(row) {
            changed.insert(row)
        }
        return changed
    }
}

/// Tracks which rows each in-flight GPU buffer still lacks.
///
/// With several frames in flight every buffer copy must receive a changed
/// row once. A row marked dirty is stale in all copies; uploading into one
/// copy clears it only there.
public struct KoreRowUploadTracker: Equatable, Sendable {
    public private(set) var rows: Int
    private var stale: [IndexSet]

    public init(bufferCount: Int, rows: Int) {
        self.rows = rows
        stale = Array(repeating: IndexSet(integersIn: 0..<rows), count: max(1, bufferCount))
    }

    public var bufferCount: Int { stale.count }

    public mutating func markDirty(_ dirty: IndexSet) {
        let clamped = dirty.intersection(IndexSet(integersIn: 0..<rows))
        guard !clamped.isEmpty else { return }
        for index in stale.indices { stale[index].formUnion(clamped) }
    }

    public mutating func markAllDirty(rows newRows: Int? = nil) {
        if let newRows { rows = newRows }
        for index in stale.indices { stale[index] = IndexSet(integersIn: 0..<rows) }
    }

    public func staleRows(in buffer: Int) -> IndexSet { stale[buffer] }

    /// Returns the rows `buffer` must receive and records them as uploaded.
    public mutating func takeStaleRows(for buffer: Int) -> IndexSet {
        let rows = stale[buffer]
        stale[buffer] = IndexSet()
        return rows
    }
}
