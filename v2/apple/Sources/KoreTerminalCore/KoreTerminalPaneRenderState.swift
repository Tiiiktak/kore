import Foundation
import KoreProtocol

/// One pane's client-side terminal: a `KoreVTEngine` fed from the daemon
/// stream, plus the bookkeeping that turns it into renderer grids.
///
/// Stream handling:
/// - `apply(_:)` seeds the engine from a `TERM_VIEWPORT` snapshot.
/// - `feed(_:)` replays `TERM_DATA`; bytes are dropped while
///   `isAwaitingSnapshot` (before the first snapshot and after a gap), since
///   they cannot be placed on a screen the engine does not have.
/// - `resetForGap()` handles `seq_gap` and daemon restarts: the engine is
///   reset and waits for the next snapshot.
/// - `resize(cols:rows:)` follows the daemon's PTY size.
///
/// Every mutation only marks the state changed. `publish()` builds the grid,
/// at most once per call, and is meant to run once per display frame.
/// Published grids follow the `KoreTerminalGrid.dirtyRows` contract. Every
/// grid carries the pane's non-zero `sourceID` and a non-zero `generation`
/// one above the previous published grid's, so no `(sourceID, generation)`
/// pair repeats. `dirtyRows` is exactly the set of rows whose cells differ
/// from the previous published grid, or `nil` when the size or default
/// colours changed or the source changed. `resetForGap()` takes a new
/// `sourceID`, so a renderer rebuilds everything instead of trusting rows
/// from the discarded screen. A grid equal to the previous one from the same
/// source is not published. Nothing is published while waiting for a
/// snapshot (before the first one and after a gap), so a pane never shows a
/// blank screen the daemon did not send; the previous grid stays up until
/// the new snapshot replaces it.
///
/// Scrollback: the pane can be scrolled into a document made of the
/// daemon's paged history (`updateServerHistory(_:baseLine:epoch:)`, the
/// lines the engine never saw), then the engine's own scrollback, then the
/// screen. On the alternate screen there is no scrollback. Selection is kept
/// in document coordinates so it stays on its text while the view scrolls,
/// while output arrives, and while the engine prunes its oldest rows.
///
/// History line numbers: with a daemon that reports monotonic scrollback
/// coordinates (`scrollback_epoch`, PROTOCOL_V2 §2.6) they are absolute
/// within the epoch, so loaded pages stay valid across daemon trims and
/// snapshots of the same epoch; another epoch drops them. Without epochs
/// they are offsets into the daemon's current ring, valid only until the
/// next trim, and the owner reloads pages after every snapshot.
///
/// Not thread-safe. Confine it to one thread, like the engine.
public final class KoreTerminalPaneRenderState {
    public let engine: KoreVTEngine
    /// Stream identity stamped on published grids. Fixed for the pane's
    /// life except that `resetForGap()` replaces it.
    public private(set) var sourceID = KoreTerminalGrid.makeSourceID()
    /// The most recently published grid.
    public private(set) var grid: KoreTerminalGrid?
    public private(set) var isAwaitingSnapshot = true
    /// True when something changed since the last `publish()`.
    public private(set) var hasPendingChanges = false
    /// Rows scrolled back from the bottom of the document; 0 follows output.
    public private(set) var scrollOffset = 0
    /// Line index of the first daemon history line the engine holds itself:
    /// pages are shown for the lines before it. From the last snapshot's
    /// `scrollback_base_line + scrollback_lines` minus the lines it seeded.
    public private(set) var historyCutoff = 0
    /// Oldest line the daemon keeps; older lines cannot be requested.
    public private(set) var historyBaseLine = 0
    /// Scrollback epoch of the last snapshot; nil from older daemons.
    public private(set) var historyEpoch: UInt64?
    /// False from a width change, or a page of a newer epoch, until the next
    /// snapshot. Both mean the daemon reflowed or renumbered its history,
    /// and the engine's own rows cannot be lined up with it: rows seeded
    /// from a snapshot are hard line breaks that do not rejoin at a new
    /// width, while the daemon's soft-wrapped rows do. The owner
    /// resubscribes for a snapshot without scrollback, which the daemon's
    /// history lines up with exactly.
    public private(set) var historyAvailable = true
    /// Absolute daemon line index of the first history line shown above the
    /// engine's scrollback. Equals `historyCutoff` when none is loaded.
    public private(set) var serverFirstLine = 0

    private var serverHistory: [Int: String] = [:]
    private var serverLines: [String] = []
    private var serverCells: [Int: [KoreCell]] = [:]
    private var lineParser: KoreVTEngine?
    private var lastHistoryCount = 0
    private var lastGeneration: UInt64 = 0
    private var publishedTop = 0
    private var publishedWasScrolled = false
    private var selectionAnchor: KoreGridPoint?
    /// For word and line selection: the unit under the first click.
    private var anchorUnit: (start: KoreGridPoint, end: KoreGridPoint)?
    private var selectionGranularity = SelectionGranularity.cell
    private var documentSelection: KoreGridSelection?
    private var rectangularSelection = false

    public enum SelectionGranularity: Sendable {
        /// Drag from cell to cell.
        case cell
        /// Double click: whole words.
        case word
        /// Triple click: whole rows.
        case line
    }

    /// Characters that end a word for double-click selection, as in
    /// Ghostty's default `selection-word-chars`; blank cells end one too.
    public static let wordBoundaries: Set<Character> = [" ", "\t", "'", "\"", "│", "`", "|", ":", ";", ",", "(", ")", "[", "]", "{", "}", "<", ">", "$"]

    public init(cols: Int = 80, rows: Int = 24, scrollback: Int = 10_000, theme: KoreVTTheme = .kore) {
        engine = KoreVTEngine(cols: cols, rows: rows, scrollback: scrollback, theme: theme)
    }

    public var cols: Int { engine.cols }
    public var rows: Int { engine.rows }

    // MARK: - Stream

    /// Re-seeds the engine from a daemon snapshot and resumes feeding.
    public func apply(_ snapshot: ViewportSnapshot) {
        engine.apply(snapshot)
        isAwaitingSnapshot = false
        scrollOffset = 0
        clearSelection()
        // The daemon joins lines with "\r\n", which Swift treats as one
        // Character, so count newline bytes rather than splitting on "\n".
        let seededLines = snapshot.scrollbackANSI.isEmpty
            ? 0 : snapshot.scrollbackANSI.utf8.reduce(1) { $1 == 0x0A ? $0 + 1 : $0 }
        historyEpoch = snapshot.scrollbackEpoch
        historyBaseLine = Int(clamping: snapshot.scrollbackBaseLine ?? 0)
        historyCutoff = historyBaseLine + max(0, Int(clamping: snapshot.scrollbackLines) - seededLines)
        historyAvailable = true
        // The owner passes the pages that are still valid for this snapshot
        // (`KoreScrollbackState.observeSnapshot`) to updateServerHistory.
        serverHistory.removeAll()
        serverCells.removeAll()
        recomputeServerLines()
        lastHistoryCount = engineHistoryRows
        _ = engine.takePrunedRowCount()
        markChanged()
    }

    /// Feeds `TERM_DATA` bytes. Returns false when they were dropped because
    /// no snapshot has been applied since the last reset.
    @discardableResult
    public func feed(_ bytes: Data) -> Bool {
        guard !isAwaitingSnapshot else { return false }
        guard !bytes.isEmpty else { return true }
        engine.feed(bytes)
        markChanged()
        return true
    }

    /// Discards the screen after a `seq_gap` or daemon restart. Output is
    /// dropped until the next `apply(_:)`.
    public func resetForGap() {
        engine.reset()
        sourceID = KoreTerminalGrid.makeSourceID()
        isAwaitingSnapshot = true
        scrollOffset = 0
        clearSelection()
        historyCutoff = 0
        serverHistory.removeAll()
        serverCells.removeAll()
        recomputeServerLines()
        lastHistoryCount = 0
        markChanged()
    }

    /// Resets the local VT engine (RIS) without waiting for a new snapshot so
    /// subsequent output paints on a clean screen immediately.
    public func resetTerminal() {
        engine.reset()
        sourceID = KoreTerminalGrid.makeSourceID()
        scrollOffset = 0
        clearSelection()
        historyCutoff = 0
        serverHistory.removeAll()
        serverCells.removeAll()
        recomputeServerLines()
        lastHistoryCount = 0
        markChanged()
    }

    public func resize(cols: Int, rows: Int) {
        guard cols > 0, rows > 0, cols != engine.cols || rows != engine.rows else { return }
        let colsChanged = cols != engine.cols
        // Count pruned rows before the resize restarts the count.
        anchorToHistory()
        engine.resize(cols: cols, rows: rows, cellPixelWidth: nil, cellPixelHeight: nil)
        _ = engine.takePrunedRowCount()
        lastHistoryCount = engineHistoryRows
        if colsChanged {
            // The daemon reflows its history at the new width (a newer
            // epoch, with epochs). Nothing lines up any more until the next
            // snapshot, with or without epochs.
            serverHistory.removeAll()
            serverCells.removeAll()
            historyAvailable = false
            recomputeServerLines()
            clearSelection()
        }
        markChanged()
    }

    /// Replaces the daemon history pages (`KoreScrollbackState.linesByIndex`),
    /// keyed by daemon line index. Only the contiguous run of lines ending
    /// just before `historyCutoff` is shown; later lines duplicate the
    /// engine's own scrollback.
    ///
    /// `baseLine`, `epoch` and `totalLines` are the coordinates the pages
    /// came with (`KoreScrollbackState`). Nothing changes while history is
    /// unavailable (pages requested before a width change are misaligned).
    /// Epochs only grow (PROTOCOL_V2 §2.6): a page of an older epoch is a
    /// late reply and is ignored; a newer epoch means the daemon renumbered
    /// its history, so history goes unavailable until the next snapshot.
    /// Returns true in that last case: the owner should resubscribe.
    @discardableResult
    public func updateServerHistory(_ lines: [Int: String], baseLine: Int = 0, epoch: UInt64? = nil,
                                    totalLines: Int? = nil) -> Bool {
        guard historyAvailable else { return false }
        if let epoch, let current = historyEpoch {
            if epoch < current { return false }
            if epoch > current {
                historyAvailable = false
                serverHistory.removeAll()
                serverCells.removeAll()
                recomputeServerLines()
                return true
            }
        }
        historyBaseLine = baseLine
        serverHistory = lines
        recomputeServerLines()
        return false
    }

    // MARK: - Scrolling

    /// Scrolls `lines` rows toward older output (negative scrolls back
    /// down). Returns true when the offset changed.
    @discardableResult
    public func scroll(by lines: Int) -> Bool {
        // Output fed since the last publish moved the history under the
        // view; anchor first so the scroll is relative to what is shown.
        anchorToHistory()
        let next = min(max(0, scrollOffset + lines), maxScrollOffset)
        guard next != scrollOffset else { return false }
        scrollOffset = next
        markChanged()
        return true
    }

    @discardableResult
    public func scrollToBottom() -> Bool {
        scroll(by: -scrollOffset)
    }

    public var maxScrollOffset: Int { documentServerRows + engineHistoryRows }

    /// True when the view shows the top of the document and the daemon has
    /// older lines that are not loaded yet.
    public var needsOlderHistory: Bool {
        nextHistoryRequestLine != nil && scrollOffset >= maxScrollOffset
    }

    /// `before_line` for the next `TERM_SCROLLBACK_REQ`, or nil when the
    /// oldest line the daemon keeps is already loaded (or history is
    /// unavailable). Send `historyEpoch` with it.
    public var nextHistoryRequestLine: Int? {
        historyAvailable && !engine.isAlternateScreen && serverFirstLine > historyBaseLine ? serverFirstLine : nil
    }

    // MARK: - Publishing

    /// Builds the grid to show if anything changed since the last call.
    /// Returns nil when nothing changed or the result equals the previous
    /// published grid.
    public func publish() -> KoreTerminalGrid? {
        guard hasPendingChanges else { return nil }
        hasPendingChanges = false
        guard !isAwaitingSnapshot else { return nil }

        let screen = engine.snapshotGrid()
        let engineDirty = screen.dirtyRows
        let history = engineHistoryRows
        anchorToHistory()
        let top = maxScrollOffset - scrollOffset
        let scrolled = scrollOffset > 0

        var next = scrolled ? compose(screen: screen, top: top, history: history) : screen
        next.sourceID = sourceID
        next.generation = 0
        next.dirtyRows = nil
        let previouslyScrolled = publishedWasScrolled
        publishedTop = top
        publishedWasScrolled = scrolled

        let previous = grid.flatMap { $0.sourceID == sourceID ? $0 : nil }
        if var previous {
            previous.generation = 0
            previous.dirtyRows = nil
            if previous == next { return nil }
        }
        // Rows the engine did not re-read are its cached copies of the
        // previous capture, which was the previous published grid unless
        // that grid was composed from scrollback.
        let candidates = scrolled || previouslyScrolled ? nil : engineDirty
        next.dirtyRows = Self.changedRows(from: previous, to: next, candidates: candidates)
        lastGeneration &+= 1
        if lastGeneration == 0 { lastGeneration = 1 }
        next.generation = lastGeneration
        grid = next
        return next
    }

    /// Rows whose cells differ, restricted to `candidates` when given; nil
    /// when the grids cannot be compared row by row.
    static func changedRows(from old: KoreTerminalGrid?, to new: KoreTerminalGrid, candidates: IndexSet?) -> IndexSet? {
        guard let old, old.cols == new.cols, old.rows == new.rows,
              old.defaultForeground == new.defaultForeground,
              old.defaultBackground == new.defaultBackground else { return nil }
        var changed = IndexSet()
        for row in candidates ?? IndexSet(integersIn: 0..<new.rows) where row < new.rows && old.row(row) != new.row(row) {
            changed.insert(row)
        }
        return changed
    }

    // MARK: - Selection

    /// Starts a selection at a cell of the published grid. With `.cell`
    /// nothing is selected until `extendSelection(to:)`, so a plain click
    /// clears it; `.word` and `.line` select the word or row under the point
    /// at once, and extending then grows by whole words or rows.
    public func beginSelection(at point: KoreGridPoint, rectangular: Bool = false,
                               granularity: SelectionGranularity = .cell) {
        anchorToHistory()
        let anchor = documentPoint(point)
        selectionAnchor = anchor
        selectionGranularity = rectangular ? .cell : granularity
        rectangularSelection = rectangular
        anchorUnit = nil
        documentSelection = nil
        guard selectionGranularity != .cell else { return }
        let unit = unitRange(at: point)
        anchorUnit = unit
        documentSelection = KoreGridSelection(start: unit.start, end: unit.end)
    }

    /// Extends the selection to a cell of the published grid. Points above
    /// or below the grid are clamped to its edge rows; see
    /// `autoscrollSelection(toward:)` for scrolling while dragging there.
    public func extendSelection(to point: KoreGridPoint) {
        guard let anchor = selectionAnchor else { return }
        anchorToHistory()
        guard let unit = anchorUnit else {
            documentSelection = KoreGridSelection(start: anchor, end: documentPoint(point), rectangular: rectangularSelection)
            return
        }
        let other = unitRange(at: point)
        documentSelection = KoreGridSelection(start: min(unit.start, other.start), end: max(unit.end, other.end))
    }

    /// While a drag is held past the top or bottom edge, scrolls one row
    /// toward it and extends the selection to the newly shown row. Returns
    /// false when the point is inside the grid or the view cannot scroll
    /// further. Call it repeatedly (e.g. on a timer) while the drag lasts.
    @discardableResult
    public func autoscrollSelection(toward point: KoreGridPoint) -> Bool {
        guard selectionAnchor != nil else { return false }
        let step: Int
        if point.row < 0 { step = 1 } else if point.row >= rows { step = -1 } else { return false }
        guard scroll(by: step) else { return false }
        // The view has not been republished yet: aim at where the edge row
        // will be after this scroll.
        publishedTop -= step
        extendSelection(to: KoreGridPoint(row: step > 0 ? 0 : rows - 1, col: point.col))
        return true
    }

    /// Selects the whole document: loaded daemon history, the engine's
    /// scrollback and the screen.
    public func selectAll() {
        anchorToHistory()
        let last = max(0, documentRowCount - 1)
        selectionAnchor = KoreGridPoint(row: 0, col: 0)
        anchorUnit = nil
        selectionGranularity = .cell
        rectangularSelection = false
        documentSelection = KoreGridSelection(start: KoreGridPoint(row: 0, col: 0),
                                              end: KoreGridPoint(row: last, col: max(0, cols - 1)))
        markChanged()
    }

    public func clearSelection() {
        selectionAnchor = nil
        anchorUnit = nil
        documentSelection = nil
    }

    /// Columns of the word under `col` in a row of cells: a run of word
    /// characters, a run of blanks, or a single boundary character. Wide
    /// characters count with their spacer cells.
    public static func wordRange(in cells: [KoreCell], at col: Int) -> ClosedRange<Int> {
        guard !cells.isEmpty else { return 0...0 }
        var col = min(max(0, col), cells.count - 1)
        while col > 0, cells[col].width == 0 { col -= 1 }
        enum Kind { case blank, boundary, word }
        func kind(_ index: Int) -> Kind {
            var index = index
            while index > 0, cells[index].width == 0 { index -= 1 }
            let text = cells[index].text
            if text.isEmpty || text.allSatisfy({ $0 == " " }) { return .blank }
            if text.count == 1, let character = text.first, wordBoundaries.contains(character) { return .boundary }
            return .word
        }
        let target = kind(col)
        var lower = col
        var upper = col
        while upper + 1 < cells.count, cells[upper + 1].width == 0 { upper += 1 }
        guard target != .boundary else { return lower...upper }
        while lower > 0, kind(lower - 1) == target {
            lower -= 1
            while lower > 0, cells[lower].width == 0 { lower -= 1 }
        }
        while upper + 1 < cells.count, kind(upper + 1) == target { upper += 1 }
        return lower...upper
    }

    /// The selection in the coordinates of the published grid, for the
    /// renderer. Rows may lie outside the grid when the selection extends
    /// beyond the visible part of the document.
    public var selection: KoreGridSelection? {
        guard var selection = documentSelection else { return nil }
        selection.start.row -= publishedTop
        selection.end.row -= publishedTop
        return selection
    }

    /// Plain text of the selection, as copied to the clipboard. Soft-wrapped
    /// lines are joined and trailing spaces trimmed.
    public func selectedText() -> String? {
        guard let selection = documentSelection else { return nil }
        let origin = KoreGridPoint(row: 0, col: 0)
        let first = max(origin, min(selection.start, selection.end))
        let last = max(selection.start, selection.end)
        guard last >= origin else { return nil }
        let serverRows = documentServerRows
        let lowCol = min(selection.start.col, selection.end.col)
        let highCol = max(selection.start.col, selection.end.col)
        var parts: [String] = []

        if first.row < serverRows {
            var lines: [String] = []
            for row in first.row...min(last.row, serverRows - 1) {
                let cells = serverRow(row)
                guard let columns = selection.columns(inRow: row, cols: cells.count) else { lines.append(""); continue }
                var text = cells[columns].filter { $0.width > 0 }.map(\.text).joined()
                while text.hasSuffix(" ") { text.removeLast() }
                lines.append(text)
            }
            parts.append(lines.joined(separator: "\n"))
        }
        if last.row >= serverRows {
            let start = first.row >= serverRows
                ? KoreVTPoint(row: first.row - serverRows, col: selection.rectangular ? lowCol : first.col)
                : KoreVTPoint(row: 0, col: selection.rectangular ? lowCol : 0)
            let end = KoreVTPoint(row: last.row - serverRows, col: selection.rectangular ? highCol : last.col)
            guard let text = engine.text(from: start, to: end, in: .screen,
                                         rectangle: selection.rectangular, unwrap: true) else { return nil }
            parts.append(text)
        }
        return parts.joined(separator: "\n")
    }

    // MARK: - Search & Hyperlinks

    public struct SearchMatch: Equatable, Hashable, Sendable {
        public var documentRow: Int
        public var cols: Range<Int>

        public init(documentRow: Int, cols: Range<Int>) {
            self.documentRow = documentRow
            self.cols = cols
        }
    }

    /// Finds every occurrence of `query` across loaded server history, engine
    /// scrollback, and the active screen, returning matches ordered top-to-bottom.
    public func searchMatches(for query: String, caseSensitive: Bool = false) -> [SearchMatch] {
        guard !query.isEmpty else { return [] }
        anchorToHistory()
        let options: String.CompareOptions = caseSensitive ? [] : [.caseInsensitive]
        var matches: [SearchMatch] = []
        let serverRows = documentServerRows
        let history = engineHistoryRows
        let engineHistory = history > 0 ? engine.historyRows(0..<history) : []
        let liveGrid = engine.snapshotGrid()

        func scan(cells: [KoreCell], documentRow: Int) {
            guard !cells.isEmpty else { return }
            var text = ""
            var colStarts: [String.Index] = []
            var colIndices: [Int] = []
            for (col, cell) in cells.enumerated() where cell.width > 0 {
                let piece = cell.text.isEmpty ? " " : cell.text
                colStarts.append(text.endIndex)
                colIndices.append(col)
                text.append(piece)
            }
            guard !text.isEmpty else { return }
            var searchStart = text.startIndex
            while searchStart < text.endIndex,
                  let range = text.range(of: query, options: options, range: searchStart..<text.endIndex) {
                let startPos = colStarts.lastIndex { $0 <= range.lowerBound } ?? 0
                let endPos = colStarts.lastIndex { $0 < range.upperBound } ?? startPos
                let startCol = colIndices[startPos]
                let endCellCol = colIndices[endPos]
                let endSpan = max(1, Int(cells[endCellCol].width))
                let endCol = min(cols, endCellCol + endSpan)
                if startCol < endCol {
                    matches.append(SearchMatch(documentRow: documentRow, cols: startCol..<endCol))
                }
                searchStart = range.upperBound
            }
        }

        for row in 0..<serverRows {
            scan(cells: serverRow(row), documentRow: row)
        }
        for (offset, rowCells) in engineHistory.enumerated() {
            scan(cells: rowCells, documentRow: serverRows + offset)
        }
        for row in 0..<liveGrid.rows {
            scan(cells: Array(liveGrid.row(row)), documentRow: serverRows + history + row)
        }
        return matches
    }

    /// Scrolls the viewport so `documentRow` is visible (centered when possible).
    @discardableResult
    public func scrollToDocumentRow(_ documentRow: Int) -> Bool {
        anchorToHistory()
        let total = documentRowCount
        guard total > 0 else { return false }
        let clamped = min(max(0, documentRow), total - 1)
        let desiredTop = min(max(0, clamped - rows / 2), maxScrollOffset)
        let desiredOffset = maxScrollOffset - desiredTop
        guard desiredOffset != scrollOffset else { return false }
        scrollOffset = desiredOffset
        markChanged()
        return true
    }

    /// Converts document-space matches to viewport-relative highlights for Metal.
    public func visibleFindHighlights(for matches: [SearchMatch], currentIndex: Int?) -> [KoreFindHighlight] {
        guard !matches.isEmpty else { return [] }
        let top = publishedTop
        let bottom = top + rows
        var out: [KoreFindHighlight] = []
        for (index, match) in matches.enumerated() where match.documentRow >= top && match.documentRow < bottom {
            out.append(KoreFindHighlight(
                row: match.documentRow - top,
                cols: match.cols,
                isCurrent: index == currentIndex
            ))
        }
        return out
    }

    private static let linkDetector: NSDataDetector? = try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue)

    /// Resolves an OSC 8 hyperlink or regex/NSDataDetector URL under viewport `point`.
    public func hyperlink(at point: KoreGridPoint) -> KoreHoveredLink? {
        guard let grid, point.row >= 0, point.row < grid.rows, point.col >= 0, point.col < grid.cols else { return nil }
        let rowCells = Array(grid.row(point.row))
        var col = point.col
        if rowCells[col].width == 0, col > 0 { col -= 1 }
        if let raw = rowCells[col].hyperlink, !raw.isEmpty, let url = Self.resolvedURL(raw) {
            var lo = col
            while lo > 0, rowCells[lo - 1].hyperlink == raw { lo -= 1 }
            var hi = col + max(1, Int(rowCells[col].width))
            while hi < rowCells.count, rowCells[hi].hyperlink == raw { hi += max(1, Int(rowCells[hi].width)) }
            return KoreHoveredLink(row: point.row, cols: lo..<min(grid.cols, hi), url: url)
        }
        // Fallback: NSDataDetector URL detection on the row's plain text.
        var line = ""
        var colOffsets: [(col: Int, span: Int, range: Range<Int>)] = []
        var utf16Len = 0
        for (index, cell) in rowCells.enumerated() where cell.width > 0 {
            let piece = cell.text.isEmpty ? " " : cell.text
            let len = (piece as NSString).length
            colOffsets.append((index, Int(cell.width), utf16Len..<(utf16Len + len)))
            line.append(piece)
            utf16Len += len
        }
        guard let detector = Self.linkDetector, utf16Len > 0 else { return nil }
        let matches = detector.matches(in: line, options: [], range: NSRange(location: 0, length: utf16Len))
        for match in matches {
            guard let url = match.url else { continue }
            let startUTF16 = match.range.location
            let endUTF16 = match.range.location + match.range.length
            guard let first = colOffsets.first(where: { $0.range.upperBound > startUTF16 }),
                  let last = colOffsets.last(where: { $0.range.lowerBound < endUTF16 }) else { continue }
            let colRange = first.col..<min(grid.cols, last.col + last.span)
            if colRange.contains(col) {
                return KoreHoveredLink(row: point.row, cols: colRange, url: url)
            }
        }
        return nil
    }

    private static func resolvedURL(_ raw: String) -> URL? {
        if let url = URL(string: raw), url.scheme != nil { return url }
        if let encoded = raw.addingPercentEncoding(withAllowedCharacters: .urlFragmentAllowed),
           let url = URL(string: encoded), url.scheme != nil { return url }
        return nil
    }

    // MARK: - Private

    private func markChanged() {
        hasPendingChanges = true
    }

    private var documentRowCount: Int { documentServerRows + engineHistoryRows + rows }

    /// The word or row under a point of the published grid, in document
    /// coordinates.
    private func unitRange(at point: KoreGridPoint) -> (start: KoreGridPoint, end: KoreGridPoint) {
        let document = documentPoint(point)
        let lastCol = max(0, cols - 1)
        guard selectionGranularity == .word, let grid else {
            return (KoreGridPoint(row: document.row, col: 0), KoreGridPoint(row: document.row, col: lastCol))
        }
        let row = min(max(0, point.row), grid.rows - 1)
        let range = Self.wordRange(in: Array(grid.row(row)), at: document.col)
        return (KoreGridPoint(row: document.row, col: range.lowerBound), KoreGridPoint(row: document.row, col: range.upperBound))
    }

    /// Keeps a scrolled-back view and the selection on the same text while
    /// output adds rows below them and the engine prunes rows above them.
    private func anchorToHistory() {
        let measured = engine.isAlternateScreen ? 0 : engine.takePrunedRowCount()
        let history = engineHistoryRows
        guard let pruned = measured else {
            // Everything the engine held at the last check is gone: the
            // selection in it, the scrolled position and, with monotonic
            // numbers, where the engine starts in the daemon's history.
            shiftEngineRows(by: -(documentRowCount + lastHistoryCount + rows), below: documentServerRows)
            if historyEpoch != nil {
                historyAvailable = false
                serverHistory.removeAll()
                serverCells.removeAll()
                recomputeServerLines()
            }
            if scrollOffset > 0 { scrollOffset = maxScrollOffset }
            lastHistoryCount = history
            return
        }
        if pruned > 0 {
            // Engine rows moved up by `pruned`; daemon history rows did not.
            let serverRows = documentServerRows
            shiftEngineRows(by: -pruned, below: serverRows)
            if publishedTop >= serverRows { publishedTop = max(serverRows, publishedTop - pruned) }
            // With monotonic numbers the engine now starts `pruned` lines
            // later in the daemon's history.
            if historyEpoch != nil {
                historyCutoff += pruned
                recomputeServerLines()
            }
        }
        if scrollOffset > 0 {
            // Rows added below the view: the growth of the scrollback plus
            // what pruning took from its top. Pruning itself does not move
            // the view's distance from the bottom.
            scrollOffset += max(0, history - lastHistoryCount + pruned)
        }
        lastHistoryCount = history
        scrollOffset = min(scrollOffset, maxScrollOffset)
    }

    /// Keeps document positions on their text when the daemon history part
    /// changes: rows in it map through their daemon line index, rows after
    /// it move with its size. A point on a line that left the document is
    /// clamped to the nearest remaining row; a selection with no remaining
    /// row is dropped.
    private func remapDocumentRows(oldFirst: Int, oldCount: Int, newFirst: Int, newCount: Int) {
        enum Mapped { case row(Int), before, after }
        func map(_ row: Int) -> Mapped {
            guard row < oldCount else { return .row(row - oldCount + newCount) }
            let line = oldFirst + max(0, row)
            if line < newFirst { return .before }
            if line >= newFirst + newCount { return .after }
            return .row(line - newFirst)
        }
        func point(_ point: KoreGridPoint, _ mapped: Mapped) -> KoreGridPoint {
            switch mapped {
            case let .row(row): return KoreGridPoint(row: row, col: point.col)
            case .before: return KoreGridPoint(row: 0, col: 0)
            case .after: return KoreGridPoint(row: newCount, col: 0)
            }
        }
        var dropped = false
        if let selection = documentSelection {
            let low = min(selection.start, selection.end), high = max(selection.start, selection.end)
            let lowMapped = map(low.row), highMapped = map(high.row)
            switch (lowMapped, highMapped) {
            case (.before, .before), (.after, .after), (.after, .before):
                dropped = true
            default:
                let start = point(low, lowMapped)
                var end = point(high, highMapped)
                if case .after = highMapped { end = KoreGridPoint(row: max(0, newCount - 1), col: max(0, cols - 1)) }
                if end < start {
                    dropped = true
                } else {
                    documentSelection = KoreGridSelection(start: start, end: end, rectangular: selection.rectangular)
                }
            }
        }
        if dropped {
            clearSelection()
        } else {
            if let anchor = selectionAnchor { selectionAnchor = point(anchor, map(anchor.row)) }
            if let unit = anchorUnit { anchorUnit = (point(unit.start, map(unit.start.row)), point(unit.end, map(unit.end.row))) }
        }
        switch map(publishedTop) {
        case let .row(row): publishedTop = max(0, row)
        case .before: publishedTop = 0
        case .after: publishedTop = newCount
        }
    }

    /// Moves selection points in the engine part of the document (rows at
    /// or after `serverRows`). A selection whose rows were all pruned is
    /// dropped; one partly pruned starts at the oldest remaining row.
    private func shiftEngineRows(by delta: Int, below serverRows: Int) {
        func shifted(_ point: KoreGridPoint) -> KoreGridPoint {
            guard point.row >= serverRows else { return point }
            let row = point.row + delta
            return row >= serverRows ? KoreGridPoint(row: row, col: point.col) : KoreGridPoint(row: serverRows, col: 0)
        }
        if var selection = documentSelection {
            let last = max(selection.start, selection.end)
            if last.row >= serverRows, last.row + delta < serverRows {
                clearSelection()
                markChanged()
                return
            }
            selection.start = shifted(selection.start)
            selection.end = shifted(selection.end)
            documentSelection = selection
            markChanged()
        }
        if let anchor = selectionAnchor { selectionAnchor = shifted(anchor) }
        if let unit = anchorUnit { anchorUnit = (shifted(unit.start), shifted(unit.end)) }
    }

    private var engineHistoryRows: Int {
        engine.isAlternateScreen ? 0 : engine.scrollbackRowCount
    }

    /// Daemon history rows in the document; none on the alternate screen.
    private var documentServerRows: Int {
        engine.isAlternateScreen ? 0 : serverLines.count
    }

    private func documentPoint(_ point: KoreGridPoint) -> KoreGridPoint {
        KoreGridPoint(row: publishedTop + min(max(0, point.row), max(0, rows - 1)),
                      col: min(max(0, point.col), max(0, cols - 1)))
    }

    private func recomputeServerLines() {
        var first = historyCutoff
        while first > 0, serverHistory[first - 1] != nil { first -= 1 }
        let lines = (first..<historyCutoff).map { serverHistory[$0] ?? "" }
        guard lines != serverLines || first != serverFirstLine else { return }
        remapDocumentRows(oldFirst: serverFirstLine, oldCount: documentServerRows,
                          newFirst: first, newCount: engine.isAlternateScreen ? 0 : lines.count)
        serverLines = lines
        serverFirstLine = first
        markChanged()
    }

    private func compose(screen: KoreTerminalGrid, top: Int, history: Int) -> KoreTerminalGrid {
        var grid = screen
        grid.cursor.visible = false
        let serverRows = documentServerRows
        let historyLow = max(0, top - serverRows)
        let historyHigh = min(history, top + rows - serverRows)
        let historyRows = historyLow < historyHigh ? engine.historyRows(historyLow..<historyHigh) : []
        for row in 0..<grid.rows {
            let document = top + row
            let cells: [KoreCell]
            if document < serverRows {
                cells = serverRow(document)
            } else if document - serverRows < history {
                let index = document - serverRows - historyLow
                cells = index >= 0 && index < historyRows.count ? historyRows[index] : []
            } else {
                let screenRow = document - serverRows - history
                cells = screenRow < screen.rows ? Array(screen.row(screenRow)) : []
            }
            let base = row * grid.cols
            for col in 0..<grid.cols {
                grid.cells[base + col] = col < cells.count ? cells[col] : .blank
            }
        }
        return grid
    }

    /// Cells of the `index`-th daemon history line in the document, parsed
    /// at the current width. Lines longer than the width are cut off.
    private func serverRow(_ index: Int) -> [KoreCell] {
        let line = serverFirstLine + index
        if let cached = serverCells[line] { return cached }
        guard index >= 0, index < serverLines.count else { return [] }
        // One spare column: with autowrap off, text past the margin keeps
        // overwriting the last column, which is then dropped.
        let parser: KoreVTEngine
        if let existing = lineParser, existing.cols == cols + 1 {
            parser = existing
        } else {
            parser = KoreVTEngine(cols: cols + 1, rows: 1, scrollback: 0, theme: engine.theme)
            parser.feed("\u{1B}[?7l")
            lineParser = parser
        }
        let text = serverLines[index].replacingOccurrences(of: "\r", with: "").replacingOccurrences(of: "\n", with: "")
        // A full reset per line: an unterminated sequence at the end of one
        // line must not swallow the next.
        parser.reset()
        parser.feed("\u{1B}[?7l")
        parser.feed(text)
        var cells = Array(parser.snapshotGrid().row(0).prefix(cols))
        // A wide character cut in half by the margin is dropped.
        if let last = cells.last, last.width == 2 { cells[cells.count - 1] = .blank }
        serverCells[line] = cells
        return cells
    }
}
