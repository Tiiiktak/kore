import Foundation

// GPU instance layouts. Each struct must match its counterpart in
// `KoreShaderSource.metal` byte for byte; `RenderTypesTests` pins the strides.

/// One solid or patterned rectangle in grid-relative device pixels. Used for
/// cell backgrounds, selection, decorations and the cursor. A zero `size`
/// produces a degenerate quad, which is how unused buffer slots are encoded.
public struct KoreRectInstance: Equatable {
    public var origin: SIMD2<Float>
    public var size: SIMD2<Float>
    /// Straight (non-premultiplied) RGBA.
    public var color: SIMD4<UInt8>
    public var mode: UInt32

    public init(origin: SIMD2<Float> = .zero, size: SIMD2<Float> = .zero, color: SIMD4<UInt8> = .zero, mode: KoreRectMode = .solid) {
        self.origin = origin
        self.size = size
        self.color = color
        self.mode = mode.rawValue
    }

    public static let empty = KoreRectInstance()
    public var isEmpty: Bool { size.x <= 0 || size.y <= 0 }
}

public enum KoreRectMode: UInt32 {
    case solid = 0
    case curly = 1
    case dotted = 2
    case dashed = 3
}

/// One glyph quad. `offset` is the bitmap's top-left corner relative to the
/// top-left of its anchor cell, in device pixels.
public struct KoreGlyphInstance: Equatable {
    public var atlasOrigin: SIMD2<UInt16>
    public var atlasSize: SIMD2<UInt16>
    public var offset: SIMD2<Int16>
    public var cell: SIMD2<UInt16>
    public var color: SIMD4<UInt8>
    public var flags: UInt32

    public static let colorGlyphFlag: UInt32 = 1

    public init(atlasOrigin: SIMD2<UInt16> = .zero, atlasSize: SIMD2<UInt16> = .zero, offset: SIMD2<Int16> = .zero,
                cell: SIMD2<UInt16> = .zero, color: SIMD4<UInt8> = .zero, flags: UInt32 = 0) {
        self.atlasOrigin = atlasOrigin
        self.atlasSize = atlasSize
        self.offset = offset
        self.cell = cell
        self.color = color
        self.flags = flags
    }

    public static let empty = KoreGlyphInstance()
    public var isEmpty: Bool { atlasSize.x == 0 || atlasSize.y == 0 }
}

public struct KoreRenderUniforms: Equatable {
    /// Render target size in pixels.
    public var viewportSize: SIMD2<Float>
    public var cellSize: SIMD2<Float>
    /// Grid top-left corner in pixels.
    public var gridOffset: SIMD2<Float>
    /// Cursor cell for block-cursor text recolouring; `0xFFFF` when unused.
    public var cursorCell: SIMD2<UInt16>
    public var cursorTextColor: SIMD4<UInt8>
    public var flags: UInt32
    public var strokeThickness: Float

    public static let cursorBlockFlag: UInt32 = 1
    public static let cursorWideFlag: UInt32 = 2

    public init(viewportSize: SIMD2<Float> = .zero, cellSize: SIMD2<Float> = .zero, gridOffset: SIMD2<Float> = .zero,
                cursorCell: SIMD2<UInt16> = SIMD2(repeating: 0xFFFF), cursorTextColor: SIMD4<UInt8> = .zero,
                flags: UInt32 = 0, strokeThickness: Float = 1) {
        self.viewportSize = viewportSize
        self.cellSize = cellSize
        self.gridOffset = gridOffset
        self.cursorCell = cursorCell
        self.cursorTextColor = cursorTextColor
        self.flags = flags
        self.strokeThickness = strokeThickness
    }
}

/// Cell geometry in device pixels at a given backing scale.
public struct KoreCellMetrics: Equatable, Sendable {
    public var cellWidth: Float
    public var cellHeight: Float
    /// Baseline distance from the cell top.
    public var baseline: Float
    /// Top of the underline stroke, from the cell top.
    public var underlineY: Float
    /// Top of the strikethrough stroke, from the cell top.
    public var strikethroughY: Float
    public var strokeThickness: Float
    /// Device pixels per point.
    public var scale: Float

    public init(cellWidth: Float, cellHeight: Float, baseline: Float, underlineY: Float,
                strikethroughY: Float, strokeThickness: Float, scale: Float) {
        self.cellWidth = cellWidth
        self.cellHeight = cellHeight
        self.baseline = baseline
        self.underlineY = underlineY
        self.strikethroughY = strikethroughY
        self.strokeThickness = strokeThickness
        self.scale = scale
    }

    /// Cell size in points, for laying out a grid in view coordinates.
    public var pointSize: CGSize {
        CGSize(width: CGFloat(cellWidth / scale), height: CGFloat(cellHeight / scale))
    }

    /// How many whole cells fit in `size` points after removing `inset` on each side.
    public func gridSize(fitting size: CGSize, inset: CGFloat = 0) -> (cols: Int, rows: Int) {
        let cell = pointSize
        guard cell.width > 0, cell.height > 0 else { return (0, 0) }
        let width = max(0, size.width - inset * 2)
        let height = max(0, size.height - inset * 2)
        return (Int((width / cell.width).rounded(.down)), Int((height / cell.height).rounded(.down)))
    }
}

/// Renderer colours that are not part of the grid itself.
public struct KoreRenderTheme: Equatable, Sendable {
    public var cursorColor: KoreANSIColor
    /// Text drawn on a focused block cursor; `nil` uses the cell background.
    public var cursorTextColor: KoreANSIColor?
    public var selectionColor: KoreANSIColor
    public var selectionOpacity: Double
    /// Opacity of the default background (and of the area around the grid)
    /// when the renderer is not opaque (`KoreMetalRenderer.isOpaque ==
    /// false`), so a backdrop behind the view shows through. 0 is fully
    /// clear. Cells with an explicit background stay opaque. Ignored by an
    /// opaque renderer.
    public var backgroundOpacity: Double

    public init(cursorColor: KoreANSIColor = KoreANSIColor(red: 0.55, green: 0.75, blue: 1.0),
                cursorTextColor: KoreANSIColor? = nil,
                selectionColor: KoreANSIColor = KoreANSIColor(red: 0.35, green: 0.55, blue: 0.95),
                selectionOpacity: Double = 0.38,
                backgroundOpacity: Double = 0) {
        self.cursorColor = cursorColor
        self.cursorTextColor = cursorTextColor
        self.selectionColor = selectionColor
        self.selectionOpacity = selectionOpacity
        self.backgroundOpacity = backgroundOpacity
    }

    public static let standard = KoreRenderTheme()
}

/// IME marked text shown at the terminal cursor while it is being composed.
/// The renderer draws it over the grid and never writes it to the grid.
public struct KorePreedit: Equatable, Sendable {
    /// Marked text from the IME, e.g. "zhong" or "中文".
    public var text: String
    /// Grid cell where the preedit starts (the terminal cursor).
    public var cursorCol: Int
    public var cursorRow: Int
    /// Caret offset inside `text`, in Characters (graphemes); nil = end of text.
    public var caret: Int?

    public init(text: String, cursorCol: Int, cursorRow: Int, caret: Int? = nil) {
        self.text = text
        self.cursorCol = cursorCol
        self.cursorRow = cursorRow
        self.caret = caret
    }
}

public struct KoreGridPoint: Equatable, Hashable, Comparable, Sendable {
    public var row: Int
    public var col: Int

    public init(row: Int, col: Int) {
        self.row = row
        self.col = col
    }

    public static func < (lhs: KoreGridPoint, rhs: KoreGridPoint) -> Bool {
        (lhs.row, lhs.col) < (rhs.row, rhs.col)
    }
}

/// A hovered OSC 8 or detected URL span in viewport coordinates, drawn with a
/// crisp underline by the Metal renderer.
public struct KoreHoveredLink: Equatable, Hashable, Sendable {
    public var row: Int
    public var cols: Range<Int>
    public var url: URL

    public init(row: Int, cols: Range<Int>, url: URL) {
        self.row = row
        self.cols = cols
        self.url = url
    }
}

/// One search match highlight in viewport coordinates, drawn behind glyphs.
public struct KoreFindHighlight: Equatable, Hashable, Sendable {
    public var row: Int
    public var cols: Range<Int>
    public var isCurrent: Bool

    public init(row: Int, cols: Range<Int>, isCurrent: Bool = false) {
        self.row = row
        self.cols = cols
        self.isCurrent = isCurrent
    }
}

/// An inclusive range of selected cells, either in reading order (the usual
/// drag selection) or as a rectangular block.
public struct KoreGridSelection: Equatable, Sendable {
    public var start: KoreGridPoint
    public var end: KoreGridPoint
    public var rectangular: Bool

    public init(start: KoreGridPoint, end: KoreGridPoint, rectangular: Bool = false) {
        self.start = start
        self.end = end
        self.rectangular = rectangular
    }

    /// Selected columns of `row`, clamped to `0..<cols`.
    public func columns(inRow row: Int, cols: Int) -> Range<Int>? {
        let first = min(start, end)
        let last = max(start, end)
        guard cols > 0, row >= first.row, row <= last.row else { return nil }
        let lower: Int
        let upper: Int
        if rectangular {
            lower = min(start.col, end.col)
            upper = max(start.col, end.col)
        } else {
            lower = row == first.row ? first.col : 0
            upper = row == last.row ? last.col : cols - 1
        }
        let clampedLower = max(0, lower)
        let clampedUpper = min(cols - 1, upper)
        guard clampedLower <= clampedUpper else { return nil }
        return clampedLower..<(clampedUpper + 1)
    }

    public func contains(row: Int, col: Int, cols: Int) -> Bool {
        columns(inRow: row, cols: cols)?.contains(col) ?? false
    }
}

/// Font variant selected by SGR bold/italic.
public struct KoreFontVariant: OptionSet, Hashable, Sendable {
    public let rawValue: UInt8
    public init(rawValue: UInt8) { self.rawValue = rawValue }

    public static let bold = KoreFontVariant(rawValue: 1)
    public static let italic = KoreFontVariant(rawValue: 2)

    public init(style: KoreANSIStyle) {
        var variant: KoreFontVariant = []
        if style.bold { variant.insert(.bold) }
        if style.italic { variant.insert(.italic) }
        self = variant
    }
}

public struct KoreGlyphKey: Hashable, Sendable {
    public var text: String
    public var variant: KoreFontVariant
    /// Cells the glyph may cover (1, or 2 for wide characters).
    public var span: UInt8

    public init(text: String, variant: KoreFontVariant = [], span: UInt8 = 1) {
        self.text = text
        self.variant = variant
        self.span = span
    }
}

/// Where a rasterized glyph lives in an atlas and how it sits in its cell.
public struct KoreGlyphEntry: Equatable, Sendable {
    public var atlasOrigin: SIMD2<UInt16>
    public var size: SIMD2<UInt16>
    public var offset: SIMD2<Int16>
    /// True when the bitmap is premultiplied RGBA (emoji) instead of coverage.
    public var isColor: Bool

    public init(atlasOrigin: SIMD2<UInt16>, size: SIMD2<UInt16>, offset: SIMD2<Int16>, isColor: Bool) {
        self.atlasOrigin = atlasOrigin
        self.size = size
        self.offset = offset
        self.isColor = isColor
    }
}

/// Supplies atlas entries to the instance builder. Returning `nil` means the
/// cluster has no visible ink (for example a space).
public protocol KoreGlyphSource: AnyObject {
    func glyph(for key: KoreGlyphKey) -> KoreGlyphEntry?
}
