import Foundation

/// A parsed run of terminal characters that share the same visual style.
public struct KoreANSISegment: Equatable, Sendable {
    public var text: String
    public var style: KoreANSIStyle
    /// Number of terminal cells the text occupies. `nil` means unreported
    /// (the parser had no cursor column context); renderers may fall back to
    /// `text.count`.
    public var cellWidth: Int?

    public init(text: String, style: KoreANSIStyle, cellWidth: Int? = nil) {
        self.text = text
        self.style = style
        self.cellWidth = cellWidth
    }
}

/// Platform-neutral RGB color used by the Apple terminal renderer.
public struct KoreANSIColor: Equatable, Hashable, Sendable {
    public var red: Double
    public var green: Double
    public var blue: Double

    public init(red: Double, green: Double, blue: Double) {
        self.red = red
        self.green = green
        self.blue = blue
    }
}

/// SGR rendition state. Colors are stored as RGB so the UI can map the 16
/// standard palette and 256-color cube to the current platform appearance.
public struct KoreANSIStyle: Equatable, Sendable {
    public var foreground: KoreANSIColor?
    public var background: KoreANSIColor?
    public var bold: Bool
    public var dim: Bool
    public var italic: Bool
    public var underline: Bool
    public var blink: Bool
    public var inverse: Bool
    public var strikethrough: Bool
    public var overline: Bool
    /// SGR 58 underline colour. `nil` means no coloured underline.
    public var underlineColor: KoreANSIColor?
    /// SGR 58 colon-form colour-space id (0/1 RGB, other values are preserved).
    public var underlineColorSpace: Int?
    /// SGR 4:x sub-style (0 off, 1 straight, 2 double, 3 curly, 4 dotted, 5 dashed).
    public var underlineStyle: Int

    public init(
        foreground: KoreANSIColor? = nil,
        background: KoreANSIColor? = nil,
        underlineColor: KoreANSIColor? = nil,
        underlineColorSpace: Int? = nil,
        underlineStyle: Int = 0,
        bold: Bool = false,
        dim: Bool = false,
        italic: Bool = false,
        underline: Bool = false,
        blink: Bool = false,
        inverse: Bool = false,
        strikethrough: Bool = false,
        overline: Bool = false
    ) {
        self.foreground = foreground
        self.background = background
        self.underlineColor = underlineColor
        self.underlineColorSpace = underlineColorSpace
        self.underlineStyle = underlineStyle
        self.bold = bold
        self.dim = dim
        self.italic = italic
        self.underline = underline
        self.blink = blink
        self.inverse = inverse
        self.strikethrough = strikethrough
        self.overline = overline
    }

    public static let defaultForeground = KoreANSIColor(red: 0.86, green: 0.88, blue: 0.92)
    public static let defaultBackground = KoreANSIColor(red: 0.04, green: 0.045, blue: 0.055)
}

/// Parses the SGR control sequences used by terminal viewport output.
///
/// The parser is deliberately platform-free so its behavior can be tested with
/// XCTest and reused by both SwiftUI and a future native VT renderer.
public struct KoreANSIParser: Sendable {
    public private(set) var style = KoreANSIStyle()

    public init() {}

    public mutating func reset() {
        style = KoreANSIStyle()
    }

    /// Parses `text` and returns styled runs. Adjacent runs with identical
    /// style are coalesced to keep SwiftUI rendering diff-friendly.
    public mutating func parse(_ text: String) -> [KoreANSISegment] {
        var segments: [KoreANSISegment] = []
        var pending = ""
        var pendingWidth = 0

        func flush() {
            guard !pending.isEmpty else { return }
            let segment = KoreANSISegment(text: pending, style: style, cellWidth: pendingWidth)
            if var last = segments.last, last.style == segment.style {
                last.text += segment.text
                last.cellWidth = (last.cellWidth ?? 0) + pendingWidth
                segments[segments.count - 1] = last
            } else {
                segments.append(segment)
            }
            pending.removeAll(keepingCapacity: true)
            pendingWidth = 0
        }

        let scalars = Array(text.unicodeScalars)
        var index = 0
        while index < scalars.count {
            let scalar = scalars[index]
            if scalar == "\u{1B}" {
                let styleBefore = style
                let sequence = parseEscape(scalars, at: &index)
                if styleBefore == style {
                    flush()
                }
                if let sequence { apply(sequence) }
                continue
            }

            switch scalar {
            case "\u{0D}":
                flush()
                // A terminal viewport snapshot normally uses CRLF for line
                // endings. LF alone moves down without returning to column 0.
                if index + 1 < scalars.count, scalars[index + 1] == "\u{0A}" {
                    let savedStyle = style
                    pending = "\n"
                    pendingWidth = 1
                    style = savedStyle
                    flush()
                    index += 2
                } else {
                    index += 1
                }
                continue
            case "\u{08}":
                if !pending.isEmpty {
                    let removed = pending.removeLast()
                    pendingWidth = max(0, pendingWidth - removed.unicodeScalars.reduce(0) {
                        $0 + Self.cellWidth(of: $1)
                    })
                    continue
                }
                index += 1
                continue
            case "\u{09}":
                // Snapshot rows are normally space-padded by the server. Expand
                // a literal tab to the next 8-column boundary so it cannot
                // survive into rendering as a ragged glyph.
                let spaces = 8 - (pendingWidth % 8)
                pending.append(String(repeating: " ", count: spaces))
                pendingWidth += spaces
                index += 1
                continue
            default:
                if scalar.value < 0x20 || scalar.value == 0x7F {
                    index += 1
                    continue
                }
                pending.unicodeScalars.append(scalar)
                pendingWidth += Self.cellWidth(of: scalar)
                index += 1
            }
        }
        flush()
        return segments
    }

    /// Terminal cell width for a scalar using the standard wide ranges.
    ///
    /// This avoids treating CJK and emoji as single-width glyphs, which would
    /// misalign prompts and boxes in the viewport. It is not full grapheme
    /// cluster segmentation; a renderer backed by libghostty-vt should use the
    /// server's own cell widths when that protocol arrives.
    public static func cellWidth(of scalar: Unicode.Scalar) -> Int {
        let value = scalar.value
        if value == 0 { return 0 }
        if value < 0x20 || (0x7F...0x9F).contains(value) { return 0 }
        if (0x0300...0x036F).contains(value)
            || (0x1AB0...0x1AFF).contains(value)
            || (0x1DC0...0x1DFF).contains(value)
            || (0x20D0...0x20FF).contains(value)
            || (0xFE00...0xFE0F).contains(value)
            || (0xFE20...0xFE2F).contains(value)
            || value == 0x200B || value == 0x200C || value == 0x200D
            || value == 0x2060 || value == 0xFEFF {
            return 0
        }
        if value >= 0x1100, isWide(value: value) { return 2 }
        return 1
    }

    private static func isWide(value: UInt32) -> Bool {
        switch value {
        case 0x1100...0x115F, 0x2329...0x232A, 0x2E80...0x303E,
             0x3041...0x33FF, 0x3400...0x4DBF, 0x4E00...0x9FFF,
             0xA000...0xA4CF, 0xAC00...0xD7A3, 0xF900...0xFAFF,
             0xFE10...0xFE19, 0xFE30...0xFE52, 0xFE54...0xFE66,
             0xFE68...0xFE6B, 0xFF00...0xFF60, 0xFFE0...0xFFE6,
             0x1F300...0x1F64F, 0x1F900...0x1F9FF, 0x1FA70...0x1FAFF,
             0x20000...0x2FFFD, 0x30000...0x3FFFD:
            return true
        default:
            return false
        }
    }

    private enum ParsedSequence: Equatable {
        case sgr([String])
        case unsupported
    }

    private mutating func parseEscape(_ scalars: [Unicode.Scalar], at index: inout Int) -> ParsedSequence? {
        let start = index
        guard start + 1 < scalars.count else {
            index = scalars.count
            return nil
        }
        let introducer = scalars[start + 1]
        guard introducer == "[" || introducer == "\u{9B}" else {
            // OSC, DCS, and character-set escapes do not modify SGR rendition.
            skipNonCSI(scalars, at: &index)
            return .unsupported
        }

        index = start + 2
        var parameters: [Unicode.Scalar] = []
        while index < scalars.count, !(0x40...0x7E).contains(scalars[index].value) {
            parameters.append(scalars[index])
            index += 1
        }
        guard index < scalars.count else {
            // Truncated CSI is consumed through the available input so a
            // streaming viewport cannot get stuck replaying the same suffix.
            index = scalars.count
            return nil
        }
        let final = scalars[index]
        index += 1
        guard final == "m" else { return .unsupported }
        let raw = String(String.UnicodeScalarView(parameters))
        let body = raw.hasPrefix("?") ? String(raw.dropFirst()) : raw
        // Colon sub-parameters (for example `4:3` curly underline or
        // `38:2::R:G:B`) must survive parsing. Splitting only on semicolons
        // keeps the sub-style available to `apply`.
        let tokens = body.split(separator: ";", omittingEmptySubsequences: false).map(String.init)
        guard !tokens.contains(where: { token in
            token.contains { character in
                guard character != ":" else { return false }
                return character < "0" || character > "9"
            }
        }) else {
            return .unsupported
        }
        // Some emitters (notably libghostty's VT formatter) use the ITU T.416
        // colon form `38:2::r:g:b` with an empty colour-space slot. Swift's
        // `Int("")` returns nil for that slot, which would break the RGB
        // argument layout. Normalise an empty slot directly after `2` to `0`.
        let normalizedTokens = tokens.map { token -> String in
            guard token.contains(":") else { return token }
            var parts = token.split(separator: ":", omittingEmptySubsequences: false).map(String.init)
            if parts.count > 1, parts[1] == "2" {
                for index in 2 ..< parts.count where parts[index].isEmpty {
                    parts[index] = "0"
                }
            }
            return parts.joined(separator: ":")
        }
        // A pure colon parameter list such as `38:2::255:0:0` belongs to the
        // SGR code in the first slot. Prepending `0` preserves the source
        // argument structure while keeping the `0` (reset) handler out of the
        // way until the whole parameter has been interpreted.
        if let first = normalizedTokens.first, first.contains(":") {
            let normalized = "0:" + first
            return .sgr(normalized.split(separator: ";", omittingEmptySubsequences: false).map(String.init))
        }
        return .sgr(normalizedTokens.isEmpty ? ["0"] : normalizedTokens)
    }

    private func skipNonCSI(_ scalars: [Unicode.Scalar], at index: inout Int) {
        index += 1
        guard index < scalars.count else { return }
        if scalars[index] == "]" {
            index += 1
            while index < scalars.count {
                if scalars[index] == "\u{07}" {
                    index += 1
                    return
                }
                if scalars[index] == "\u{1B}", index + 1 < scalars.count, scalars[index + 1] == "\\" {
                    index += 2
                    return
                }
                index += 1
            }
            return
        }
        if scalars[index] == "P", index + 2 < scalars.count, scalars[index + 1] == "$" {
            index += 2
            while index + 1 < scalars.count {
                if scalars[index] == "\u{1B}", scalars[index + 1] == "\\" {
                    index += 2
                    return
                }
                index += 1
            }
            return
        }
        // Two-character ESC sequences, including charset designation.
        index += 1
    }

    private mutating func apply(_ sequence: ParsedSequence) {
        guard case let .sgr(rawValues) = sequence else { return }
        let values = rawValues
        let subparameters: [[Int?]] = values.map { token in
            token.split(separator: ":", omittingEmptySubsequences: false).map { Int($0) }
        }
        var index = 0
        while index < subparameters.count {
            let parts = subparameters[index]
            let value = parts[0] ?? 0
            if value == 0, parts.count > 1 {
                // A colon-form SGR sequence is encoded as `0:<code>:...` so
                // the leading zero does not reset the parameters that follow.
                // Dispatch on the embedded code without mutating style.
                let embedded = parts.dropFirst().map { $0 ?? 0 }
                if embedded.first == 38 || embedded.first == 48 {
                    let code = embedded[0]
                    Self.applyColor(Array(embedded.dropFirst()), isForeground: code == 38, to: &style)
                } else if embedded.first == 4, embedded.count >= 2 {
                    // `4:3` normalises to `[0, 4, 3]`. The embedded SGR 4
                    // selects an underline sub-style, not an SGR 0/3.
                    let sub = embedded[1]
                    style.underline = sub != 0
                    style.underlineStyle = sub == 0 ? 0 : ((1...5).contains(sub) ? sub : 1)
                }
                index += parts.count
                continue
            }
            switch value {
            case 0:
                style = KoreANSIStyle()
            case 1:
                style.bold = true
            case 2:
                style.dim = true
            case 3:
                style.italic = true
            case 4:
                style.underline = true
                // SGR 4:x selects a underline sub-style. Only 0 (off) and the
                // styled variants 1...5 are recognised; unknown values fall
                // back to a straight underline.
                if parts.count > 1, let sub = parts[1] {
                    if sub == 0 {
                        style.underline = false
                        style.underlineStyle = 0
                    } else {
                        style.underlineStyle = (1...5).contains(sub) ? sub : 1
                    }
                } else {
                    style.underlineStyle = 1
                }
            case 21:
                // SGR 21 is double underline in some terminals and bold-off
                // in others; ghostty emits 4:2 for double underline, so keep
                // 21 as the widely used bold-off code.
                style.bold = false
            case 58:
                Self.applyUnderlineColor(subparameters: subparameters, index: &index, to: &style)
                continue
            case 59:
                style.underlineColor = nil
                style.underlineColorSpace = nil
            case 5, 6:
                style.blink = true
            case 7:
                style.inverse = true
            case 9:
                style.strikethrough = true
            case 22:
                style.bold = false
                style.dim = false
            case 23:
                style.italic = false
            case 24:
                style.underline = false
                style.underlineStyle = 0
            case 25:
                style.blink = false
            case 27:
                style.inverse = false
            case 29:
                style.strikethrough = false
            case 39:
                style.foreground = nil
            case 49:
                style.background = nil
            case 30...37:
                style.foreground = Self.palette[value - 30]
            case 40...47:
                style.background = Self.palette[value - 40]
            case 90...97:
                style.foreground = Self.brightPalette[value - 90]
            case 100...107:
                style.background = Self.brightPalette[value - 100]
            case 38, 48:
                let isForeground = value == 38
                guard index + 1 < subparameters.count else { index += 1; break }
                if subparameters[index].count > 1 {
                    // Colon form `38:5:N` / `38:2:cs:r:g:b` (also accepted
                    // as `38:2::r:g:b` with an empty colour-space slot).
                    let parts = subparameters[index].compactMap { $0 }
                    Self.applyColor(Array(parts.dropFirst()), isForeground: isForeground, to: &style)
                    index += subparameters[index].count - 1
                } else if index + 1 < subparameters.count, (subparameters[index + 1][0] ?? 0) == 5,
                          index + 2 < subparameters.count, let colorIndex = subparameters[index + 2][0] {
                    let color = Self.xterm256(colorIndex)
                    if let color {
                        if isForeground { style.foreground = color } else { style.background = color }
                    }
                    index += 2
                } else if index + 1 < subparameters.count, (subparameters[index + 1][0] ?? 0) == 2,
                          index + 4 < subparameters.count {
                    let color = KoreANSIColor(
                        red: Double(Self.clamp(((subparameters[index + 2].last ?? 0)!))) / 255,
                        green: Double(Self.clamp(((subparameters[index + 3].last ?? 0)!))) / 255,
                        blue: Double(Self.clamp(((subparameters[index + 4].last ?? 0)!))) / 255
                    )
                    if isForeground { style.foreground = color } else { style.background = color }
                    index += 4
                } else if index + 1 < subparameters.count, (subparameters[index + 1][0] ?? 0) == 1,
                          index + 4 < subparameters.count {
                    // CMYK form (38;4;...) is not displayable here; consume
                    // the remaining arguments so they are not misread as SGR.
                    index += 4
                }
            default:
                break
            }
            index += max(1, parts.count - 1)
        }
    }

    /// Apply SGR 58 (`38`-style color arguments for text decoration).
    ///
    /// Supports `58;5;N`, `58;2;R;G;B`, and `58;2;CS;R;G;B`. The index is
    /// left on the last consumed argument so the caller's `index += 1` moves
    /// to the next SGR code.
    private static func applyUnderlineColor(
        subparameters: [[Int?]],
        index: inout Int,
        to style: inout KoreANSIStyle
    ) {
        guard index + 1 < subparameters.count else { return }
        if subparameters[index].count > 1 {
            // Colon form attached to the SGR 58 slot, for example
            // `58:2::255:0:0` or `58:5:196`.
            let parts = subparameters[index].compactMap { $0 }
            if parts.count >= 2, parts[1] == 5, parts.count >= 3 {
                style.underlineColor = xterm256(parts[2])
                style.underlineColorSpace = nil
            } else if parts.count >= 2, parts[1] == 2, parts.count >= 4 {
                let rgb = Array(parts.suffix(3))
                style.underlineColor = KoreANSIColor(
                    red: Double(clamp(rgb[0])) / 255,
                    green: Double(clamp(rgb[1])) / 255,
                    blue: Double(clamp(rgb[2])) / 255
                )
                style.underlineColorSpace = nil
            }
            index += subparameters[index].count - 1
            return
        }
        let mode = (subparameters[index + 1][0] ?? 0)
        if mode == 5, index + 2 < subparameters.count, let colorIndex = subparameters[index + 2][0] {
            style.underlineColor = xterm256(colorIndex)
            style.underlineColorSpace = nil
            index += 2
        } else if mode == 2, index + 4 < subparameters.count {
            // The colon form `58:2:cs:r:g:b` carries its components inside
            // one SGR argument; the semicolon form uses three arguments.
            if subparameters[index + 2].count > 1 {
                let parts = subparameters[index + 2].compactMap { $0 }
                // `58:2:cs:r:g:b` carries five components; `58:2::r:g:b`
                // leaves the colour-space slot empty.
                guard parts.count >= 4 else { index += 1; return }
                let rgb = Array(parts.suffix(3))
                style.underlineColor = KoreANSIColor(
                    red: Double(clamp(rgb[0])) / 255,
                    green: Double(clamp(rgb[1])) / 255,
                    blue: Double(clamp(rgb[2])) / 255
                )
                style.underlineColorSpace = parts.count >= 5 ? parts[1] : nil
                index += subparameters[index + 2].count - 1
                return
            }
            let red = (subparameters[index + 2].last ?? 0)!
            let green = (subparameters[index + 3].last ?? 0)!
            let blue = (subparameters[index + 4].last ?? 0)!
            style.underlineColor = KoreANSIColor(
                red: Double(clamp((red))) / 255,
                green: Double(clamp((green))) / 255,
                blue: Double(clamp((blue))) / 255
            )
            style.underlineColorSpace = nil
            index += 4
        }
    }

    private static func clamp(_ value: Int) -> Int {
        min(255, max(0, value))
    }

    /// Apply a colon-form colour payload (`38:5:N` / `38:2:cs:r:g:b`) to the
    /// foreground or background. `payload` starts at the colour-mode slot.
    private static func applyColor(
        _ payload: [Int],
        isForeground: Bool,
        to style: inout KoreANSIStyle
    ) {
        guard let mode = payload.first else { return }
        if mode == 5, payload.count >= 2 {
            if let color = xterm256(payload[1]) {
                if isForeground { style.foreground = color } else { style.background = color }
            }
            return
        }
        guard mode == 2, payload.count >= 4 else { return }
        let rgb = Array(payload.suffix(3))
        let color = KoreANSIColor(
            red: Double(clamp(rgb[0])) / 255,
            green: Double(clamp(rgb[1])) / 255,
            blue: Double(clamp(rgb[2])) / 255
        )
        if isForeground { style.foreground = color } else { style.background = color }
    }

    private static let palette: [KoreANSIColor] = [
        KoreANSIColor(red: 0.11, green: 0.12, blue: 0.14),
        KoreANSIColor(red: 0.78, green: 0.20, blue: 0.20),
        KoreANSIColor(red: 0.24, green: 0.72, blue: 0.36),
        KoreANSIColor(red: 0.82, green: 0.68, blue: 0.22),
        KoreANSIColor(red: 0.28, green: 0.50, blue: 0.86),
        KoreANSIColor(red: 0.72, green: 0.34, blue: 0.78),
        KoreANSIColor(red: 0.20, green: 0.70, blue: 0.76),
        KoreANSIColor(red: 0.80, green: 0.82, blue: 0.84),
    ]

    private static let brightPalette: [KoreANSIColor] = [
        KoreANSIColor(red: 0.40, green: 0.43, blue: 0.47),
        KoreANSIColor(red: 0.96, green: 0.38, blue: 0.38),
        KoreANSIColor(red: 0.44, green: 0.88, blue: 0.52),
        KoreANSIColor(red: 0.96, green: 0.84, blue: 0.42),
        KoreANSIColor(red: 0.48, green: 0.67, blue: 0.98),
        KoreANSIColor(red: 0.88, green: 0.55, blue: 0.92),
        KoreANSIColor(red: 0.42, green: 0.86, blue: 0.90),
        KoreANSIColor(red: 0.98, green: 0.98, blue: 0.98),
    ]

    private static func xterm256(_ value: Int) -> KoreANSIColor? {
        let value = clamp(value)
        if value < 16 {
            return value < 8 ? palette[value] : brightPalette[value - 8]
        }
        if value < 232 {
            let cube = value - 16
            let components: [Double] = [0.0, 0.37, 0.56, 0.72, 0.86, 1.0]
            let red = components[Int(cube / 36)]
            let green = components[Int((cube / 6) % 6)]
            let blue = components[Int(cube % 6)]
            return KoreANSIColor(red: red, green: green, blue: blue)
        }
        let gray = 0.08 + Double(value - 232) * (0.84 / 23.0)
        return KoreANSIColor(red: gray, green: gray, blue: gray)
    }
}
