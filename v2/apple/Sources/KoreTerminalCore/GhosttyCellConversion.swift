// libghostty-vt 1.1.0 ships no x86_64 iOS simulator slice; there
// KoreVTEngine is KoreVTUnavailableEngine (see KoreVTUnavailableEngine.swift).
#if !(targetEnvironment(simulator) && arch(x86_64))
import Foundation
import GhosttyVt
import KoreProtocol

// Style flag bits from <ghostty/vt/style.h>. The header defines them as cast
// macros, which Swift does not import.
private let styleFlagBold: UInt16 = 1 << 0
private let styleFlagItalic: UInt16 = 1 << 1
private let styleFlagFaint: UInt16 = 1 << 2
private let styleFlagBlink: UInt16 = 1 << 3
private let styleFlagInverse: UInt16 = 1 << 4
private let styleFlagInvisible: UInt16 = 1 << 5
private let styleFlagStrikethrough: UInt16 = 1 << 6
private let styleFlagOverline: UInt16 = 1 << 7
private let styleUnderlineShift: UInt16 = 8
private let styleUnderlineMask: UInt16 = 0x7 << 8

/// The pieces of one cell read out of libghostty, before conversion.
struct GhosttyCellParts {
    var text: String
    var wide: GhosttyCellWide
    var style: GhosttyStyle
    var foreground: GhosttyColorRgb?
    var background: GhosttyColorRgb?
    var hyperlink: String?
}

enum GhosttyCellConversion {
    static func resolve(_ color: GhosttyStyleColor, palette: [GhosttyColorRgb]) -> GhosttyColorRgb? {
        switch UInt32(color.tag) {
        case GHOSTTY_STYLE_COLOR_RGB.rawValue:
            return color.value.rgb
        case GHOSTTY_STYLE_COLOR_PALETTE.rawValue:
            return palette[Int(color.value.palette)]
        default:
            return nil
        }
    }

    static func cell(from parts: GhosttyCellParts, palette: [GhosttyColorRgb]) -> KoreCell {
        let flags = parts.style.flags
        let underlineStyle = Int((flags & styleUnderlineMask) >> styleUnderlineShift)
        let invisible = flags & styleFlagInvisible != 0
        var style = KoreANSIStyle(
            foreground: parts.foreground.map(KoreANSIColor.init),
            background: parts.background.map(KoreANSIColor.init),
            underlineColor: resolve(parts.style.underline_color, palette: palette).map(KoreANSIColor.init),
            underlineStyle: underlineStyle,
            bold: flags & styleFlagBold != 0,
            dim: flags & styleFlagFaint != 0,
            italic: flags & styleFlagItalic != 0,
            underline: underlineStyle != 0,
            blink: flags & styleFlagBlink != 0,
            inverse: flags & styleFlagInverse != 0,
            strikethrough: flags & styleFlagStrikethrough != 0,
            overline: flags & styleFlagOverline != 0
        )
        // KoreANSIStyle has no "invisible" attribute (SGR 8). Hiding the glyph
        // and its decorations keeps the background and cell geometry intact.
        if invisible {
            style.underline = false
            style.underlineStyle = 0
            style.strikethrough = false
            style.overline = false
        }

        switch parts.wide {
        case GHOSTTY_CELL_WIDE_SPACER_TAIL:
            return KoreCell(text: "", width: 0, style: style, hyperlink: parts.hyperlink)
        case GHOSTTY_CELL_WIDE_WIDE:
            return KoreCell(text: invisible || parts.text.isEmpty ? " " : parts.text, width: 2, style: style, hyperlink: parts.hyperlink)
        case GHOSTTY_CELL_WIDE_SPACER_HEAD:
            // Placeholder at the end of a soft-wrapped row whose wide
            // character moved to the next row.
            return KoreCell(text: " ", width: 1, style: style, hyperlink: nil)
        default:
            return KoreCell(text: invisible || parts.text.isEmpty ? " " : parts.text, width: 1, style: style, hyperlink: parts.hyperlink)
        }
    }

    static func string(fromScalars scalars: UnsafeBufferPointer<UInt32>) -> String {
        var text = String.UnicodeScalarView()
        for value in scalars {
            text.append(Unicode.Scalar(value) ?? "\u{FFFD}")
        }
        return String(text)
    }

    static func cellWide(_ cell: GhosttyCell) -> GhosttyCellWide {
        var wide = GHOSTTY_CELL_WIDE_NARROW
        _ = ghostty_cell_get(cell, GHOSTTY_CELL_DATA_WIDE, &wide)
        return wide
    }

    static func cellHasHyperlink(_ cell: GhosttyCell) -> Bool {
        var value = false
        return ghostty_cell_get(cell, GHOSTTY_CELL_DATA_HAS_HYPERLINK, &value) == GHOSTTY_SUCCESS && value
    }

    /// Background of a cell that holds only a color (erase with a non-default
    /// background), which lives in the cell content rather than its style.
    static func contentBackground(_ cell: GhosttyCell, palette: [GhosttyColorRgb]) -> GhosttyColorRgb? {
        var tag = GHOSTTY_CELL_CONTENT_CODEPOINT
        guard ghostty_cell_get(cell, GHOSTTY_CELL_DATA_CONTENT_TAG, &tag) == GHOSTTY_SUCCESS else { return nil }
        switch tag {
        case GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE:
            var index: GhosttyColorPaletteIndex = 0
            guard ghostty_cell_get(cell, GHOSTTY_CELL_DATA_COLOR_PALETTE, &index) == GHOSTTY_SUCCESS else { return nil }
            return palette[Int(index)]
        case GHOSTTY_CELL_CONTENT_BG_COLOR_RGB:
            var rgb = GhosttyColorRgb()
            guard ghostty_cell_get(cell, GHOSTTY_CELL_DATA_COLOR_RGB, &rgb) == GHOSTTY_SUCCESS else { return nil }
            return rgb
        default:
            return nil
        }
    }

    static func hyperlink(at ref: inout GhosttyGridRef) -> String? {
        var length = 0
        let probe = ghostty_grid_ref_hyperlink_uri(&ref, nil, 0, &length)
        guard probe == GHOSTTY_OUT_OF_SPACE, length > 0 else { return nil }
        var bytes = [UInt8](repeating: 0, count: length)
        let result = bytes.withUnsafeMutableBufferPointer {
            ghostty_grid_ref_hyperlink_uri(&ref, $0.baseAddress, $0.count, &length)
        }
        guard result == GHOSTTY_SUCCESS else { return nil }
        return String(decoding: bytes.prefix(length), as: UTF8.self)
    }

    /// Reads one cell through a grid reference. Slower than the render state
    /// but works anywhere in the screen, including scrollback.
    static func cell(at ref: inout GhosttyGridRef, palette: [GhosttyColorRgb]) -> KoreCell {
        var raw: GhosttyCell = 0
        guard ghostty_grid_ref_cell(&ref, &raw) == GHOSTTY_SUCCESS else { return .blank }
        var style = GhosttyStyle()
        _ = ghostty_grid_ref_style(&ref, &style)

        var stack = [UInt32](repeating: 0, count: 8)
        var count = 0
        var result = stack.withUnsafeMutableBufferPointer {
            ghostty_grid_ref_graphemes(&ref, $0.baseAddress, $0.count, &count)
        }
        if result == GHOSTTY_OUT_OF_SPACE {
            stack = [UInt32](repeating: 0, count: count)
            result = stack.withUnsafeMutableBufferPointer {
                ghostty_grid_ref_graphemes(&ref, $0.baseAddress, $0.count, &count)
            }
        }
        let text = result == GHOSTTY_SUCCESS
            ? stack.withUnsafeBufferPointer { string(fromScalars: UnsafeBufferPointer(rebasing: $0.prefix(count))) }
            : ""

        let parts = GhosttyCellParts(
            text: text,
            wide: cellWide(raw),
            style: style,
            foreground: resolve(style.fg_color, palette: palette),
            background: contentBackground(raw, palette: palette) ?? resolve(style.bg_color, palette: palette),
            hyperlink: cellHasHyperlink(raw) ? hyperlink(at: &ref) : nil
        )
        return cell(from: parts, palette: palette)
    }
}

extension KoreVTTheme {
    func paletteRGB() -> [GhosttyColorRgb] {
        var table = [GhosttyColorRgb](repeating: GhosttyColorRgb(), count: 256)
        table.withUnsafeMutableBufferPointer { ghostty_color_palette_default($0.baseAddress) }
        for (index, color) in palette.prefix(256).enumerated() {
            table[index] = GhosttyColorRgb(color)
        }
        return table
    }
}

extension GhosttyColorRgb {
    init(_ color: KoreANSIColor) {
        func channel(_ value: Double) -> UInt8 { UInt8((min(max(value, 0), 1) * 255).rounded()) }
        self.init(r: channel(color.red), g: channel(color.green), b: channel(color.blue))
    }
}

extension KoreANSIColor {
    init(_ rgb: GhosttyColorRgb) {
        self.init(red: Double(rgb.r) / 255, green: Double(rgb.g) / 255, blue: Double(rgb.b) / 255)
    }
}

#endif
