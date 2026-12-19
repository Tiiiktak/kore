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
    /// Rows changed since the previous grid handed to the renderer; `nil`
    /// means everything may have changed.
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
        self.dirtyRows = nil
    }

    public subscript(row: Int, col: Int) -> KoreCell {
        get { cells[row * cols + col] }
        set { cells[row * cols + col] = newValue }
    }

    public func row(_ index: Int) -> ArraySlice<KoreCell> {
        cells[(index * cols)..<((index + 1) * cols)]
    }
}
