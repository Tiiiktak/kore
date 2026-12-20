import SwiftUI
import KoreProtocol
import KoreTerminalCore

/// The pane's colours by colour scheme. Dark keeps Kore's terminal theme
/// (`KoreVTTheme.kore`). Light follows Rex's light panes: a white terminal
/// in Classic (measured rgb 255 in `main-window-metrics.md`), and in Glass
/// a 236 header band over a 241 terminal (interaction inventory,
/// Scenario 9).
///
/// The VT engine is created with the dark theme (in KoreTerminalCore), so
/// in Light the grid is recoloured before drawing: the default colours
/// become the light ones, and cells in one of the 16 dark palette colours
/// get the light palette's colour. Colours a program sets itself (OSC 10/11,
/// 256-colour and true-colour cells) are left alone.
enum PaneTheme {
    static let light = KoreVTTheme(
        foreground: rgb(0x1F, 0x23, 0x28),
        background: rgb(0xFF, 0xFF, 0xFF),
        palette: [
            rgb(0x24, 0x29, 0x2F), rgb(0xCF, 0x22, 0x2E), rgb(0x11, 0x63, 0x29), rgb(0x9A, 0x67, 0x00),
            rgb(0x09, 0x69, 0xDA), rgb(0x82, 0x50, 0xDF), rgb(0x1B, 0x7C, 0x83), rgb(0x6E, 0x77, 0x81),
            rgb(0x57, 0x60, 0x6A), rgb(0xA4, 0x0E, 0x26), rgb(0x1A, 0x7F, 0x37), rgb(0x7D, 0x4E, 0x00),
            rgb(0x21, 0x8B, 0xFF), rgb(0xA4, 0x75, 0xF9), rgb(0x31, 0x92, 0xAA), rgb(0x8C, 0x95, 0x9F),
        ]
    )

    static func vtTheme(_ scheme: ColorScheme) -> KoreVTTheme { scheme == .dark ? .kore : light }

    /// The cursor: Kore's light blue on dark, a dark grey on light.
    static func renderTheme(_ scheme: ColorScheme) -> KoreRenderTheme {
        scheme == .dark ? .standard : KoreRenderTheme(cursorColor: rgb(0x3A, 0x3D, 0x42))
    }

    /// The card's terminal area. In Glass it is drawn at
    /// `PaneFill.cardOpacity`.
    static func terminalFill(_ scheme: ColorScheme, glass: Bool) -> Color {
        if scheme == .light { return .white }
        return glass ? glassTerminalFill : color(KoreVTTheme.kore.background)
    }

    /// Dark Glass: a lifted, slightly blue grey (rgb 18,21,26), because at
    /// half opacity Kore's near-black terminal colour left the card darker
    /// than Rex's (13 vs 17 over black).
    static let glassTerminalFill = Color(red: 18 / 255, green: 21 / 255, blue: 26 / 255)

    /// The header band: the terminal's colour, as in Rex.
    static func headerFill(_ scheme: ColorScheme, glass: Bool) -> Color {
        terminalFill(scheme, glass: glass)
    }

    /// Rex's card hairlines: focused about rgb 198,199,198, unfocused about
    /// 221,220,220 (Light). Dark keeps the same contrast step.
    static func border(_ scheme: ColorScheme, focused: Bool) -> Color {
        if scheme == .dark { return Color.white.opacity(focused ? 0.22 : 0.09) }
        return focused ? Color(red: 198 / 255, green: 199 / 255, blue: 198 / 255)
            : Color(red: 221 / 255, green: 220 / 255, blue: 220 / 255)
    }

    // MARK: Recolouring

    /// The grid in `scheme`'s colours. Dark returns it unchanged.
    static func recolor(_ grid: KoreTerminalGrid, for scheme: ColorScheme) -> KoreTerminalGrid {
        guard scheme == .light else { return grid }
        var out = grid
        // Another identity, so a renderer that showed the dark grid with this
        // generation redraws instead of keeping it.
        if out.sourceID != 0 { out.sourceID ^= lightSourceSalt }
        let dark = KoreVTTheme.kore
        if key(out.defaultBackground) == key(dark.background) { out.defaultBackground = light.background }
        if key(out.defaultForeground) == key(dark.foreground) { out.defaultForeground = light.foreground }
        for index in out.cells.indices {
            let style = out.cells[index].style
            let fg = style.foreground.flatMap(mapped)
            let bg = style.background.flatMap(mapped)
            guard fg != nil || bg != nil else { continue }
            if let fg { out.cells[index].style.foreground = fg }
            if let bg { out.cells[index].style.background = bg }
        }
        return out
    }

    private static let lightSourceSalt: UInt64 = 0x4C49_4748_545F_5448

    /// Dark palette colour (8-bit) to light palette colour.
    private static let paletteMap: [UInt32: KoreANSIColor] = {
        var map: [UInt32: KoreANSIColor] = [:]
        for (index, color) in KoreVTTheme.kore.palette.enumerated() where index < light.palette.count {
            map[key(color)] = light.palette[index]
        }
        return map
    }()

    private static func mapped(_ color: KoreANSIColor) -> KoreANSIColor? { paletteMap[key(color)] }

    private static func key(_ color: KoreANSIColor) -> UInt32 {
        func channel(_ value: Double) -> UInt32 { UInt32((min(max(value, 0), 1) * 255).rounded()) }
        return channel(color.red) << 16 | channel(color.green) << 8 | channel(color.blue)
    }

    private static func rgb(_ r: Int, _ g: Int, _ b: Int) -> KoreANSIColor {
        KoreANSIColor(red: Double(r) / 255, green: Double(g) / 255, blue: Double(b) / 255)
    }

    static func color(_ c: KoreANSIColor) -> Color { Color(red: c.red, green: c.green, blue: c.blue) }
}
