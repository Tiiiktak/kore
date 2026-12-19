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
/// daemon's paged history (`updateServerHistory(_:)`, the lines the engine
/// never saw), then the engine's own scrollback, then the screen. On the
/// alternate screen there is no scrollback. Selection is kept in document
/// coordinates so it stays on its text while the view scrolls.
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
    /// Number of daemon history lines (from line 0) that the engine does not
    /// hold, taken from the last snapshot's `scrollback_lines`.
    public private(set) var historyCutoff = 0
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
    private var documentSelection: KoreGridSelection?
    private var rectangularSelection = false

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
        let seededLines = snapshot.scrollbackANSI.isEmpty
            ? 0 : snapshot.scrollbackANSI.split(separator: "\n", omittingEmptySubsequences: false).count
        historyCutoff = max(0, Int(clamping: snapshot.scrollbackLines) - seededLines)
        // Line numbers of earlier pages belong to the old history; the caller
        // must load pages again for this snapshot.
        serverHistory.removeAll()
        serverCells.removeAll()
        recomputeServerLines()
        lastHistoryCount = engineHistoryRows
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

    public func resize(cols: Int, rows: Int) {
        guard cols > 0, rows > 0, cols != engine.cols || rows != engine.rows else { return }
        let colsChanged = cols != engine.cols
        engine.resize(cols: cols, rows: rows, cellPixelWidth: nil, cellPixelHeight: nil)
        if colsChanged {
            // The daemon reflows its history at the new width, so loaded
            // pages no longer line up with its line numbers.
            serverHistory.removeAll()
            serverCells.removeAll()
            recomputeServerLines()
            clearSelection()
        }
        markChanged()
    }

    /// Replaces the daemon history pages (`KoreScrollbackState.linesByIndex`).
    /// Only the contiguous run of lines ending just before `historyCutoff`
    /// is shown; later lines duplicate the engine's own scrollback.
    ///
    /// `lineOffset` is added to every page index first. The daemon numbers
    /// history lines from the start of its current ring, which moves when
    /// it trims old lines; once the protocol reports a monotonic base line,
    /// pass `snapshotBase - pageBase` here to keep pages aligned. Until then
    /// it is 0 and pages are reloaded after every snapshot, gap or width
    /// change, which is when the numbering is known to shift.
    public func updateServerHistory(_ lines: [Int: String], lineOffset: Int = 0) {
        if lineOffset == 0 {
            serverHistory = lines
        } else {
            serverHistory = Dictionary(uniqueKeysWithValues: lines.map { ($0.key + lineOffset, $0.value) })
        }
        recomputeServerLines()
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
        !engine.isAlternateScreen && serverFirstLine > 0 && scrollOffset >= maxScrollOffset
    }

    /// `before_line` for the next `TERM_SCROLLBACK_REQ`, or nil when the
    /// beginning of the daemon history is already loaded.
    public var nextHistoryRequestLine: Int? {
        serverFirstLine > 0 ? serverFirstLine : nil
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

    /// Starts a selection at a cell of the published grid. Nothing is
    /// selected until `extendSelection(to:)`, so a plain click clears it.
    public func beginSelection(at point: KoreGridPoint, rectangular: Bool = false) {
        selectionAnchor = documentPoint(point)
        rectangularSelection = rectangular
        documentSelection = nil
    }

    public func extendSelection(to point: KoreGridPoint) {
        guard let anchor = selectionAnchor else { return }
        documentSelection = KoreGridSelection(start: anchor, end: documentPoint(point), rectangular: rectangularSelection)
    }

    public func clearSelection() {
        selectionAnchor = nil
        documentSelection = nil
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
        let first = min(selection.start, selection.end)
        let last = max(selection.start, selection.end)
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

    // MARK: - Private

    private func markChanged() {
        hasPendingChanges = true
    }

    /// Keeps a scrolled-back view on the same text while output adds
    /// history rows under it.
    private func anchorToHistory() {
        let history = engineHistoryRows
        if scrollOffset > 0, history > lastHistoryCount {
            scrollOffset += history - lastHistoryCount
        }
        lastHistoryCount = history
        scrollOffset = min(scrollOffset, maxScrollOffset)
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
        // Lines loaded above the document push existing text down.
        let added = lines.count - serverLines.count
        if added != 0 {
            selectionAnchor?.row += added
            documentSelection?.start.row += added
            documentSelection?.end.row += added
            publishedTop += added
        }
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
