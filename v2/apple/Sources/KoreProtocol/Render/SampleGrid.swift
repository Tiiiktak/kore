import Foundation

/// Builds grids for previews, demos and renderer tests without a server.
public enum KoreSampleGrid {
    /// A grid exercising colours, CJK, emoji, combining marks, every underline
    /// style, strikethrough, inverse, dim, bold/italic and the cursor.
    public static func make(cols: Int = 80, rows: Int = 24) -> KoreTerminalGrid {
        var writer = Writer(grid: KoreTerminalGrid(cols: cols, rows: rows))
        let green = KoreANSIColor(red: 0.44, green: 0.88, blue: 0.52)
        let blue = KoreANSIColor(red: 0.48, green: 0.67, blue: 0.98)
        let yellow = KoreANSIColor(red: 0.96, green: 0.84, blue: 0.42)
        let red = KoreANSIColor(red: 0.96, green: 0.38, blue: 0.38)
        let magenta = KoreANSIColor(red: 0.88, green: 0.55, blue: 0.92)

        writer.put("kore", KoreANSIStyle(foreground: green, bold: true))
        writer.put(" ~/src/kore ", KoreANSIStyle(foreground: blue))
        writer.put("(main)", KoreANSIStyle(foreground: magenta, italic: true))
        writer.put(" $ ", KoreANSIStyle())
        writer.put("ls --color", KoreANSIStyle())
        writer.newline()

        writer.put("Bold", KoreANSIStyle(bold: true)); writer.put(" ")
        writer.put("Italic", KoreANSIStyle(italic: true)); writer.put(" ")
        writer.put("BoldItalic", KoreANSIStyle(bold: true, italic: true)); writer.put(" ")
        writer.put("Dim", KoreANSIStyle(dim: true)); writer.put(" ")
        writer.put("Inverse", KoreANSIStyle(inverse: true)); writer.put(" ")
        writer.put("Strike", KoreANSIStyle(strikethrough: true)); writer.put(" ")
        writer.put("Overline", KoreANSIStyle(overline: true))
        writer.newline()

        writer.put("single", KoreANSIStyle(underlineStyle: 1, underline: true)); writer.put(" ")
        writer.put("double", KoreANSIStyle(underlineStyle: 2, underline: true)); writer.put(" ")
        writer.put("curly", KoreANSIStyle(underlineColor: red, underlineStyle: 3, underline: true)); writer.put(" ")
        writer.put("dotted", KoreANSIStyle(underlineStyle: 4, underline: true)); writer.put(" ")
        writer.put("dashed", KoreANSIStyle(underlineColor: yellow, underlineStyle: 5, underline: true))
        writer.newline()

        writer.put("CJK: ", KoreANSIStyle())
        writer.put("你好，世界", KoreANSIStyle(foreground: yellow))
        writer.put(" 日本語 ", KoreANSIStyle())
        writer.put("한국어", KoreANSIStyle(foreground: magenta))
        writer.newline()

        writer.put("Emoji: ", KoreANSIStyle())
        writer.put("🚀 ✅ 🦀 👍🏽 🇯🇵", KoreANSIStyle())
        writer.put("  Combining: ", KoreANSIStyle())
        writer.put("e\u{301} n\u{303} a\u{308}\u{332}", KoreANSIStyle(foreground: green))
        writer.newline()

        // ANSI 16-colour backgrounds, then a 256-colour ramp.
        let palette: [KoreANSIColor] = [
            KoreANSIColor(red: 0.11, green: 0.12, blue: 0.14), KoreANSIColor(red: 0.78, green: 0.20, blue: 0.20),
            KoreANSIColor(red: 0.24, green: 0.72, blue: 0.36), KoreANSIColor(red: 0.82, green: 0.68, blue: 0.22),
            KoreANSIColor(red: 0.28, green: 0.50, blue: 0.86), KoreANSIColor(red: 0.72, green: 0.34, blue: 0.78),
            KoreANSIColor(red: 0.20, green: 0.70, blue: 0.76), KoreANSIColor(red: 0.80, green: 0.82, blue: 0.84),
        ]
        for (index, color) in palette.enumerated() {
            writer.put(" \(index) ", KoreANSIStyle(foreground: index == 7 ? palette[0] : nil, background: color))
        }
        writer.newline()
        let ramp = max(0, min(cols, 72))
        for index in 0..<ramp {
            let t = Double(index) / Double(max(1, ramp - 1))
            let color = KoreANSIColor(red: t, green: 0.4 + 0.4 * sin(t * .pi), blue: 1 - t)
            writer.put(" ", KoreANSIStyle(background: color))
        }
        writer.newline()

        writer.put("╭─────────────╮", KoreANSIStyle(foreground: blue)); writer.newline()
        writer.put("│ box drawing │", KoreANSIStyle(foreground: blue)); writer.newline()
        writer.put("╰─────────────╯", KoreANSIStyle(foreground: blue)); writer.newline()

        writer.put("$ ", KoreANSIStyle(foreground: green, bold: true))
        writer.put("echo 'Metal renderer'", KoreANSIStyle())
        var grid = writer.grid
        grid.cursor = KoreGridCursor(col: writer.col, row: writer.row, visible: true, shape: .block, blinking: false)
        grid.title = "Kore Metal renderer demo"
        return grid
    }

    /// Dense grid with a style change every few cells, for benchmarks.
    public static func dense(cols: Int, rows: Int) -> KoreTerminalGrid {
        var grid = KoreTerminalGrid(cols: cols, rows: rows)
        let alphabet = Array("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789{}[]()<>=+-*/")
        for row in 0..<rows {
            for col in 0..<cols {
                let seed = row &* 31 &+ col &* 7
                var style = KoreANSIStyle()
                if seed % 5 == 0 {
                    style.foreground = KoreANSIColor(red: Double(seed % 7) / 7, green: Double(seed % 11) / 11, blue: 0.8)
                }
                if seed % 13 == 0 { style.background = KoreANSIColor(red: 0.2, green: 0.1, blue: 0.3) }
                if seed % 17 == 0 { style.bold = true }
                if (col / 8) % 6 == 1 { style.underline = true; style.underlineStyle = 1 + (row % 5) }
                grid[row, col] = KoreCell(text: String(alphabet[seed % alphabet.count]), style: style)
            }
        }
        return grid
    }

    private struct Writer {
        var grid: KoreTerminalGrid
        var row = 0
        var col = 0

        mutating func put(_ text: String, _ style: KoreANSIStyle = KoreANSIStyle()) {
            for character in text {
                let width = character.unicodeScalars.reduce(0) { max($0, KoreANSIParser.cellWidth(of: $1)) }
                // Emoji-presentation scalars (✅, flags) are wide even where
                // the parser's East Asian width table says otherwise.
                let cells = character.unicodeScalars.first!.properties.isEmojiPresentation ? 2 : max(1, width)
                guard row < grid.rows else { return }
                // A wide character never fits a grid narrower than itself;
                // its spacer would land in the next row or past the end.
                guard cells <= grid.cols else { continue }
                if col + cells > grid.cols { newline() }
                guard row < grid.rows else { return }
                grid[row, col] = KoreCell(text: String(character), width: UInt8(cells), style: style)
                if cells == 2 {
                    grid[row, col + 1] = KoreCell(text: "", width: 0, style: style)
                }
                col += cells
            }
        }

        mutating func newline() {
            row += 1
            col = 0
        }
    }
}
