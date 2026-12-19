import SwiftUI
import KoreProtocol

/// Cell metrics for the monospaced terminal grid.
///
/// The values match the metrics the input bridge already uses for hit
/// testing (8x14 points). Keeping them in one place avoids the previous drift
/// where the cursor and mouse coordinates disagreed with the rendered text.
struct TerminalGridMetrics {
    var cellWidth: CGFloat = 8
    var lineHeight: CGFloat = 14
    var fontSize: CGFloat = 12

    static let standard = TerminalGridMetrics()
}

/// One rendered terminal line: a styled run with its starting column.
struct TerminalLine: Identifiable, Equatable {
    let id: Int
    let column: Int
    let cells: Int
    let segments: [KoreANSISegment]

    var isEmpty: Bool { segments.isEmpty }
}

/// Pure layout helpers for the viewport renderer.
///
/// The server snapshot is already a grid: rows joined by CRLF, with trailing
/// blank rows trimmed. Turning it into explicit cells here makes CJK width,
/// zero-width combining marks, cursor placement and future selection logic
/// deterministic and unit-testable instead of relying on SwiftUI's text
/// layout to guess terminal columns.
enum TerminalGridLayout {
    /// Build positioned segments for a single line of parser output.
    static func line(id: Int = 0, segments: [KoreANSISegment]) -> TerminalLine {
        var column = 0
        var positioned: [KoreANSISegment] = []
        positioned.reserveCapacity(segments.count)
        for segment in segments {
            guard !segment.text.isEmpty else { continue }
            var adjusted = segment
            // A newline can only appear inside a segment when the input used
            // a bare LF; the parser keeps it as a one-cell line break.
            if segment.text == "\n" {
                adjusted.cellWidth = 0
            } else if segment.cellWidth == nil {
                adjusted.cellWidth = segment.text.unicodeScalars.reduce(0) {
                    $0 + KoreANSIParser.cellWidth(of: $1)
                }
            }
            positioned.append(adjusted)
            column += adjusted.cellWidth ?? 0
        }
        return TerminalLine(id: id, column: 0, cells: column, segments: positioned)
    }

    /// Split parser output into terminal rows at explicit newline segments.
    static func lines(from segments: [KoreANSISegment]) -> [TerminalLine] {
        var rows: [TerminalLine] = []
        var current: [KoreANSISegment] = []
        var column = 0

        func flush() {
            let line = TerminalLine(id: rows.count, column: 0, cells: column, segments: current)
            rows.append(line)
            current.removeAll(keepingCapacity: true)
            column = 0
        }

        for segment in segments {
            if segment.text == "\n" {
                flush()
                continue
            }
            guard !segment.text.isEmpty else { continue }
            var adjusted = segment
            let width = segment.cellWidth ?? segment.text.unicodeScalars.reduce(0) {
                $0 + KoreANSIParser.cellWidth(of: $1)
            }
            adjusted.cellWidth = width
            current.append(adjusted)
            column += width
        }
        flush()
        return rows
    }

    /// Number of cells a rendered line occupies.
    static func cellCount(of segments: [KoreANSISegment]) -> Int {
        segments.reduce(0) { total, segment in
            if segment.text == "\n" { return total }
            return total + (segment.cellWidth ?? segment.text.unicodeScalars.reduce(0) {
                $0 + KoreANSIParser.cellWidth(of: $1)
            })
        }
    }

    /// Total rows needed to display `text`, including newline terminators.
    static func rowCount(of text: String) -> Int {
        max(1, text.components(separatedBy: "\n").count)
    }
}

/// Renders a parsed terminal viewport with explicit cell positions.
///
/// This is still a transitional renderer on top of SwiftUI `Text`. It fixes
/// the most visible correctness issues of the previous implementation:
/// - per-row, per-segment absolute column offsets instead of an HStack that
///   ignores trailing padding and tabs,
/// - wide CJK and emoji glyphs advancing two columns,
/// - SGR 4:x underline sub-styles and SGR 58 underline colours,
/// - an explicit cursor rectangle derived from cell coordinates.
struct TerminalGridView: View {
    let text: String
    let cursorX: Int
    let cursorY: Int
    let cursorVisible: Bool
    let cursorStyle: UInt8
    let metrics: TerminalGridMetrics

    init(
        text: String,
        cursorX: Int,
        cursorY: Int,
        cursorVisible: Bool,
        cursorStyle: UInt8,
        metrics: TerminalGridMetrics = .standard
    ) {
        self.text = text
        self.cursorX = cursorX
        self.cursorY = cursorY
        self.cursorVisible = cursorVisible
        self.cursorStyle = cursorStyle
        self.metrics = metrics
    }

    private var rows: [TerminalLine] {
        var parser = KoreANSIParser()
        return TerminalGridLayout.lines(from: parser.parse(text))
    }

    var body: some View {
        return ZStack(alignment: .topLeading) {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(rows) { line in
                    TerminalRowView(line: line, metrics: metrics)
                        .frame(height: metrics.lineHeight, alignment: .topLeading)
                }
            }
            .frame(maxWidth: .infinity, alignment: .topLeading)

            if cursorVisible {
                TerminalCursorView(
                    column: cursorX,
                    row: cursorY,
                    style: cursorStyle,
                    metrics: metrics
                )
            }
        }
    }
}

private struct TerminalRowView: View {
    let line: TerminalLine
    let metrics: TerminalGridMetrics

    var body: some View {
        ZStack(alignment: .topLeading) {
            Color.clear
            HStack(spacing: 0) {
                ForEach(Array(line.segments.enumerated()), id: \.offset) { _, segment in
                    TerminalSegmentView(segment: segment, metrics: metrics)
                        .frame(width: CGFloat(segment.cellWidth ?? 0) * metrics.cellWidth, alignment: .leading)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(height: metrics.lineHeight, alignment: .top)
    }
}

private struct TerminalSegmentView: View {
    let segment: KoreANSISegment
    let metrics: TerminalGridMetrics

    private var style: KoreANSIStyle { segment.style }

    private var foreground: Color {
        let color = style.inverse
            ? (style.background ?? KoreANSIStyle.defaultBackground)
            : (style.foreground ?? KoreANSIStyle.defaultForeground)
        return Color(red: color.red, green: color.green, blue: color.blue)
    }

    private var background: Color? {
        guard style.inverse || style.background != nil else { return nil }
        let color = style.inverse
            ? (style.foreground ?? KoreANSIStyle.defaultForeground)
            : style.background!
        return Color(red: color.red, green: color.green, blue: color.blue)
    }

    private var underlineColor: Color {
        if let underlineColor = style.underlineColor {
            return Color(red: underlineColor.red, green: underlineColor.green, blue: underlineColor.blue)
        }
        return foreground
    }

    private var font: Font {
        var font = Font.system(size: metrics.fontSize, design: .monospaced)
        if style.bold { font = font.weight(.semibold) }
        if style.dim { font = font.leading(.tight) }
        if style.italic { font = font.italic() }
        return font
    }

    var body: some View {
        ZStack(alignment: .topLeading) {
            if let background {
                Rectangle().fill(background)
            }
            Text(segment.text)
                .font(font)
                .foregroundStyle(foreground)
                .frame(maxWidth: .infinity, alignment: .leading)
                .overlay(alignment: .bottom) {
                    if style.underline {
                        underline
                    }
                }
                .overlay {
                    if style.strikethrough {
                        Rectangle().fill(foreground).frame(height: 1)
                    }
                }
                .overlay(alignment: .top) {
                    if style.overline {
                        Rectangle().fill(foreground).frame(height: 1)
                    }
                }
        }
        .frame(height: metrics.lineHeight, alignment: .top)
        .clipped()
    }

    @ViewBuilder
    private var underline: some View {
        switch style.underlineStyle {
        case 2:
            VStack(spacing: 1) {
                Rectangle().fill(underlineColor).frame(height: 1)
                Rectangle().fill(underlineColor).frame(height: 1)
            }
            .frame(height: 3)
        case 3:
            Text(String(repeating: "‿", count: max(1, Int((segment.cellWidth ?? 1) ))))
                .font(.system(size: metrics.fontSize))
                .foregroundStyle(underlineColor)
                .offset(y: 1)
        case 4:
            Text(String(repeating: "┄", count: max(1, (segment.cellWidth ?? 1))))
                .font(.system(size: metrics.fontSize))
                .foregroundStyle(underlineColor)
        case 5:
            Text(String(repeating: "┅", count: max(1, (segment.cellWidth ?? 1))))
                .font(.system(size: metrics.fontSize))
                .foregroundStyle(underlineColor)
        default:
            Rectangle().fill(underlineColor).frame(height: 1)
        }
    }
}

private struct TerminalCursorView: View {
    let column: Int
    let row: Int
    let style: UInt8
    let metrics: TerminalGridMetrics

    private var color: Color {
        Color(red: 0.55, green: 0.75, blue: 1.0)
    }

    var body: some View {
        Group {
            switch style {
            case 3, 4:
                Rectangle().fill(color)
                    .frame(width: metrics.cellWidth, height: 2)
                    .offset(y: metrics.lineHeight - 2)
            case 5, 6:
                Rectangle().fill(color)
                    .frame(width: 2, height: metrics.lineHeight)
            default:
                Rectangle().fill(color.opacity(0.75))
                    .frame(width: metrics.cellWidth, height: metrics.lineHeight)
            }
        }
        .offset(
            x: CGFloat(max(0, column)) * metrics.cellWidth,
            y: CGFloat(max(0, row)) * metrics.lineHeight
        )
        .allowsHitTesting(false)
    }
}
