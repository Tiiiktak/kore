import Foundation

/// One screen cell as produced by a client-side VT engine and consumed by a
/// renderer. `text` holds a whole grapheme cluster; a wide character occupies
/// a cell with `width == 2` followed by a spacer cell with `width == 0`.
public struct KoreCell: Equatable, Sendable {
    public var text: String
    public var width: UInt8
    public var style: KoreANSIStyle
    /// OSC 8 hyperlink target, if any.
    public var hyperlink: String?

    public init(text: String = " ", width: UInt8 = 1, style: KoreANSIStyle = KoreANSIStyle(), hyperlink: String? = nil) {
        self.text = text
        self.width = width
        self.style = style
        self.hyperlink = hyperlink
    }

    public static let blank = KoreCell()
}

public enum KoreCursorShape: String, Equatable, Sendable {
    case block, underline, bar
}

public struct KoreGridCursor: Equatable, Sendable {
    public var col: Int
    public var row: Int
    public var visible: Bool
    public var shape: KoreCursorShape
    public var blinking: Bool

    public init(col: Int = 0, row: Int = 0, visible: Bool = true, shape: KoreCursorShape = .block, blinking: Bool = false) {
        self.col = col
        self.row = row
        self.visible = visible
        self.shape = shape
        self.blinking = blinking
    }
}

/// The visible screen of one terminal: the contract between the VT engine
/// (which produces it) and the renderer (which draws it). Cells are row-major.
public struct KoreTerminalGrid: Equatable, Sendable {
    public var cols: Int
    public var rows: Int
    public var cells: [KoreCell]
    public var cursor: KoreGridCursor
    public var defaultForeground: KoreANSIColor
    public var defaultBackground: KoreANSIColor
    public var modeBits: UInt32
    public var isAlternateScreen: Bool
    public var title: String
    public var cwd: String
    /// Identity of the stream (one VT engine instance) that produced this
    /// grid; `0` means "no identity". Generations are only comparable
    /// between grids with the same non-zero `sourceID`.
    ///
    /// Producers that set `generation` must also set `sourceID`, to a value
    /// that stays fixed for the life of the stream and differs from every
    /// other stream in the process (`KoreTerminalGrid.makeSourceID()`).
    /// Without it, a consumer reused for another session (SwiftUI may keep
    /// the same view) could match the new stream's generation against the
    /// old one's and keep rows from the wrong screen.
    public var sourceID: UInt64
    /// Sequence number of this snapshot within its `sourceID`; `0` means
    /// "not tracked". A producer that tracks dirty rows bumps it by exactly
    /// one per emitted grid, and never emits two different grids with the
    /// same `(sourceID, generation)`.
    public var generation: UInt64
    /// Rows changed relative to the grid with `generation - 1` from the same
    /// source; `nil` means everything may have changed.
    ///
    /// This is only a hint. Hosts such as SwiftUI coalesce updates, so a
    /// consumer may never see the intermediate grid that `dirtyRows` was
    /// computed against. Consumers must trust `dirtyRows` only when
    /// `directlyFollows(previous)` holds for the grid they last processed;
    /// otherwise they diff rows against that grid.
    /// `KoreMetalRenderer.update(grid:)` follows this rule.
    public var dirtyRows: IndexSet?

    public init(cols: Int, rows: Int,
                defaultForeground: KoreANSIColor = KoreANSIColor(red: 0.85, green: 0.86, blue: 0.88),
                defaultBackground: KoreANSIColor = KoreANSIColor(red: 0.04, green: 0.045, blue: 0.055)) {
        self.init(cols: cols, rows: rows,
                  cells: Array(repeating: .blank, count: max(0, cols) * max(0, rows)),
                  defaultForeground: defaultForeground, defaultBackground: defaultBackground)
    }

    /// Wraps cells the caller already filled, without allocating a blank
    /// screen first. `cells.count` must be `cols * rows`.
    public init(cols: Int, rows: Int, cells: [KoreCell],
                defaultForeground: KoreANSIColor = KoreANSIColor(red: 0.85, green: 0.86, blue: 0.88),
                defaultBackground: KoreANSIColor = KoreANSIColor(red: 0.04, green: 0.045, blue: 0.055)) {
        self.cols = max(0, cols)
        self.rows = max(0, rows)
        precondition(cells.count == self.cols * self.rows, "cells.count \(cells.count) != \(self.cols) x \(self.rows)")
        self.cells = cells
        self.cursor = KoreGridCursor()
        self.defaultForeground = defaultForeground
        self.defaultBackground = defaultBackground
        self.modeBits = 0
        self.isAlternateScreen = false
        self.title = ""
        self.cwd = ""
        self.sourceID = 0
        self.generation = 0
        self.dirtyRows = nil
    }

    /// A random non-zero stream identity for `sourceID`.
    public static func makeSourceID() -> UInt64 {
        UInt64.random(in: 1...UInt64.max)
    }

    /// Whether this grid carries a source identity and a tracked generation.
    public var isTracked: Bool { sourceID != 0 && generation != 0 }

    /// `true` when this grid is the next snapshot after `previous` from the
    /// same stream, which is the only case where `dirtyRows` is valid
    /// relative to `previous`.
    public func directlyFollows(_ previous: KoreTerminalGrid) -> Bool {
        isTracked && previous.isTracked && sourceID == previous.sourceID
            && generation == previous.generation &+ 1
    }

    /// Cheap identity check for hosts that are handed the same grid again:
    /// tracked grids compare `(sourceID, generation)` in O(1); untracked
    /// grids fall back to comparing every field.
    public func isSameSnapshot(as other: KoreTerminalGrid) -> Bool {
        if isTracked && other.isTracked {
            return sourceID == other.sourceID && generation == other.generation
        }
        return self == other
    }

    public subscript(row: Int, col: Int) -> KoreCell {
        get { cells[row * cols + col] }
        set { cells[row * cols + col] = newValue }
    }

    public func row(_ index: Int) -> ArraySlice<KoreCell> {
        cells[(index * cols)..<((index + 1) * cols)]
    }
}
