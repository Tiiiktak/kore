import SwiftUI
import KoreProtocol
import KoreTerminalCore

/// Named terminal color themes selectable from Settings > Themes and
/// applied live to `PaneTheme` & the Metal terminal renderer.
struct KoreTerminalThemePreset: Identifiable, Equatable, Hashable {
    let id: String
    let name: String
    let isDark: Bool
    let vtTheme: KoreVTTheme
    let cursorColor: KoreANSIColor
    let selectionColor: KoreANSIColor

    static func == (lhs: KoreTerminalThemePreset, rhs: KoreTerminalThemePreset) -> Bool {
        lhs.id == rhs.id
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(id)
    }

    static let all: [KoreTerminalThemePreset] = [
        KoreTerminalThemePreset(
            id: "kore-dark", name: "Kore Dark", isDark: true,
            vtTheme: .kore,
            cursorColor: KoreANSIColor(red: 0.55, green: 0.75, blue: 1.0),
            selectionColor: KoreANSIColor(red: 0.35, green: 0.55, blue: 0.95)
        ),
        KoreTerminalThemePreset(
            id: "kore-light", name: "Kore Light", isDark: false,
            vtTheme: PaneTheme.light,
            cursorColor: KoreANSIColor(red: 0.23, green: 0.24, blue: 0.26),
            selectionColor: KoreANSIColor(red: 0.25, green: 0.52, blue: 0.92)
        ),
        KoreTerminalThemePreset(
            id: "tokyo-night", name: "Tokyo Night", isDark: true,
            vtTheme: KoreVTTheme(
                foreground: rgb(0xC0, 0xCA, 0xF5),
                background: rgb(0x1A, 0x1B, 0x26),
                palette: [
                    rgb(0x15, 0x16, 0x1E), rgb(0xF7, 0x76, 0x8E), rgb(0x9E, 0xCE, 0x6A), rgb(0xE0, 0xAF, 0x68),
                    rgb(0x7A, 0xA2, 0xF7), rgb(0xBB, 0x9A, 0xF7), rgb(0x7D, 0xCF, 0xFF), rgb(0xA9, 0xB1, 0xD6),
                    rgb(0x41, 0x48, 0x68), rgb(0xF7, 0x76, 0x8E), rgb(0x9E, 0xCE, 0x6A), rgb(0xE0, 0xAF, 0x68),
                    rgb(0x7A, 0xA2, 0xF7), rgb(0xBB, 0x9A, 0xF7), rgb(0x7D, 0xCF, 0xFF), rgb(0xC0, 0xCA, 0xF5),
                ]
            ),
            cursorColor: rgb(0x7A, 0xA2, 0xF7),
            selectionColor: rgb(0x36, 0x4A, 0x82)
        ),
        KoreTerminalThemePreset(
            id: "catppuccin-mocha", name: "Catppuccin Mocha", isDark: true,
            vtTheme: KoreVTTheme(
                foreground: rgb(0xCD, 0xD6, 0xF4),
                background: rgb(0x1E, 0x1E, 0x2E),
                palette: [
                    rgb(0x45, 0x47, 0x5A), rgb(0xF3, 0x8B, 0xA8), rgb(0xA6, 0xE3, 0xA1), rgb(0xF9, 0xE2, 0xAF),
                    rgb(0x89, 0xB4, 0xFA), rgb(0xF5, 0xC2, 0xE7), rgb(0x94, 0xE2, 0xD5), rgb(0xBA, 0xC2, 0xDE),
                    rgb(0x58, 0x5B, 0x70), rgb(0xF3, 0x8B, 0xA8), rgb(0xA6, 0xE3, 0xA1), rgb(0xF9, 0xE2, 0xAF),
                    rgb(0x89, 0xB4, 0xFA), rgb(0xF5, 0xC2, 0xE7), rgb(0x94, 0xE2, 0xD5), rgb(0xA6, 0xAD, 0xC8),
                ]
            ),
            cursorColor: rgb(0xF5, 0xE0, 0xDC),
            selectionColor: rgb(0x58, 0x5B, 0x70)
        ),
        KoreTerminalThemePreset(
            id: "dracula", name: "Dracula", isDark: true,
            vtTheme: KoreVTTheme(
                foreground: rgb(0xF8, 0xF8, 0xF2),
                background: rgb(0x28, 0x2A, 0x36),
                palette: [
                    rgb(0x21, 0x22, 0x2C), rgb(0xFF, 0x55, 0x55), rgb(0x50, 0xFA, 0x7B), rgb(0xF1, 0xFA, 0x8C),
                    rgb(0xBD, 0x93, 0xF9), rgb(0xFF, 0x79, 0xC6), rgb(0x8B, 0xE9, 0xFD), rgb(0xF8, 0xF8, 0xF2),
                    rgb(0x62, 0x72, 0xA4), rgb(0xFF, 0x6E, 0x6E), rgb(0x69, 0xFF, 0x94), rgb(0xFF, 0xFF, 0xA5),
                    rgb(0xD6, 0xAC, 0xFF), rgb(0xFF, 0x92, 0xDF), rgb(0xA4, 0xFF, 0xFF), rgb(0xFF, 0xFF, 0xFF),
                ]
            ),
            cursorColor: rgb(0xBD, 0x93, 0xF9),
            selectionColor: rgb(0x44, 0x47, 0x5A)
        ),
        KoreTerminalThemePreset(
            id: "nord", name: "Nord", isDark: true,
            vtTheme: KoreVTTheme(
                foreground: rgb(0xD8, 0xDE, 0xE9),
                background: rgb(0x2E, 0x34, 0x40),
                palette: [
                    rgb(0x3B, 0x42, 0x52), rgb(0xBF, 0x61, 0x6A), rgb(0xA3, 0xBE, 0x8C), rgb(0xEB, 0xCB, 0x8B),
                    rgb(0x81, 0xA1, 0xC1), rgb(0xB4, 0x8E, 0xAD), rgb(0x88, 0xC0, 0xD0), rgb(0xE5, 0xE9, 0xF0),
                    rgb(0x4C, 0x56, 0x6A), rgb(0xBF, 0x61, 0x6A), rgb(0xA3, 0xBE, 0x8C), rgb(0xEB, 0xCB, 0x8B),
                    rgb(0x81, 0xA1, 0xC1), rgb(0xB4, 0x8E, 0xAD), rgb(0x8F, 0xBC, 0xBB), rgb(0xEC, 0xEF, 0xF4),
                ]
            ),
            cursorColor: rgb(0x88, 0xC0, 0xD0),
            selectionColor: rgb(0x43, 0x4C, 0x5E)
        ),
        KoreTerminalThemePreset(
            id: "solarized-dark", name: "Solarized Dark", isDark: true,
            vtTheme: KoreVTTheme(
                foreground: rgb(0x83, 0x94, 0x96),
                background: rgb(0x00, 0x2B, 0x36),
                palette: [
                    rgb(0x07, 0x36, 0x42), rgb(0xDC, 0x32, 0x2F), rgb(0x85, 0x99, 0x00), rgb(0xB5, 0x89, 0x00),
                    rgb(0x26, 0x8B, 0xD2), rgb(0xD3, 0x36, 0x82), rgb(0x2A, 0xA1, 0x98), rgb(0xEE, 0xE8, 0xD5),
                    rgb(0x00, 0x2B, 0x36), rgb(0xCB, 0x4B, 0x16), rgb(0x58, 0x6E, 0x75), rgb(0x65, 0x7B, 0x83),
                    rgb(0x83, 0x94, 0x96), rgb(0x6C, 0x71, 0xC4), rgb(0x93, 0xA1, 0xA1), rgb(0xFD, 0xF6, 0xE3),
                ]
            ),
            cursorColor: rgb(0x26, 0x8B, 0xD2),
            selectionColor: rgb(0x07, 0x36, 0x42)
        ),
        KoreTerminalThemePreset(
            id: "solarized-light", name: "Solarized Light", isDark: false,
            vtTheme: KoreVTTheme(
                foreground: rgb(0x65, 0x7B, 0x83),
                background: rgb(0xFD, 0xF6, 0xE3),
                palette: [
                    rgb(0x07, 0x36, 0x42), rgb(0xDC, 0x32, 0x2F), rgb(0x85, 0x99, 0x00), rgb(0xB5, 0x89, 0x00),
                    rgb(0x26, 0x8B, 0xD2), rgb(0xD3, 0x36, 0x82), rgb(0x2A, 0xA1, 0x98), rgb(0xEE, 0xE8, 0xD5),
                    rgb(0x00, 0x2B, 0x36), rgb(0xCB, 0x4B, 0x16), rgb(0x58, 0x6E, 0x75), rgb(0x65, 0x7B, 0x83),
                    rgb(0x83, 0x94, 0x96), rgb(0x6C, 0x71, 0xC4), rgb(0x93, 0xA1, 0xA1), rgb(0xFD, 0xF6, 0xE3),
                ]
            ),
            cursorColor: rgb(0x26, 0x8B, 0xD2),
            selectionColor: rgb(0xEE, 0xE8, 0xD5)
        ),
        KoreTerminalThemePreset(
            id: "gruvbox-dark", name: "Gruvbox Dark", isDark: true,
            vtTheme: KoreVTTheme(
                foreground: rgb(0xEB, 0xDB, 0xB2),
                background: rgb(0x28, 0x28, 0x28),
                palette: [
                    rgb(0x28, 0x28, 0x28), rgb(0xCC, 0x24, 0x1D), rgb(0x98, 0x97, 0x1A), rgb(0xD7, 0x99, 0x21),
                    rgb(0x45, 0x85, 0x88), rgb(0xB1, 0x62, 0x86), rgb(0x68, 0x9D, 0x6A), rgb(0xA8, 0x99, 0x84),
                    rgb(0x92, 0x83, 0x74), rgb(0xFB, 0x49, 0x34), rgb(0xB8, 0xBB, 0x26), rgb(0xFA, 0xBD, 0x2F),
                    rgb(0x83, 0xA5, 0x98), rgb(0xD3, 0x86, 0x9B), rgb(0x8E, 0xC0, 0x7C), rgb(0xEB, 0xDB, 0xB2),
                ]
            ),
            cursorColor: rgb(0xFE, 0x80, 0x19),
            selectionColor: rgb(0x50, 0x49, 0x45)
        ),
    ]

    static func preset(id: String) -> KoreTerminalThemePreset? {
        all.first { $0.id == id }
    }

    private static func rgb(_ r: Int, _ g: Int, _ b: Int) -> KoreANSIColor {
        KoreANSIColor(red: Double(r) / 255, green: Double(g) / 255, blue: Double(b) / 255)
    }
}

/// Live-selected light & dark terminal themes persisted in UserDefaults.
@MainActor
final class KoreThemeSelectionStore: ObservableObject {
    static let shared = KoreThemeSelectionStore()

    private enum Keys {
        static let darkTheme = "kore.theme.selected.dark"
        static let lightTheme = "kore.theme.selected.light"
    }

    @Published var darkThemeID: String {
        didSet { UserDefaults.standard.set(darkThemeID, forKey: Keys.darkTheme) }
    }
    @Published var lightThemeID: String {
        didSet { UserDefaults.standard.set(lightThemeID, forKey: Keys.lightTheme) }
    }

    init() {
        darkThemeID = UserDefaults.standard.string(forKey: Keys.darkTheme) ?? "kore-dark"
        lightThemeID = UserDefaults.standard.string(forKey: Keys.lightTheme) ?? "kore-light"
    }

    func activePreset(for scheme: ColorScheme) -> KoreTerminalThemePreset {
        let id = scheme == .dark ? darkThemeID : lightThemeID
        return KoreTerminalThemePreset.preset(id: id)
            ?? (scheme == .dark ? KoreTerminalThemePreset.all[0] : KoreTerminalThemePreset.all[1])
    }
}

/// Live Advanced Appearance sliders (Glass transparency, tint, corner radius)
/// wired to `WindowBackdrop`, `PaneFill`, and `PaneCardView`.
@MainActor
final class KoreAdvancedAppearanceStore: ObservableObject {
    static let shared = KoreAdvancedAppearanceStore()

    private enum Keys {
        static let windowTransparency = "kore.appearance.advanced.windowTransparency"
        static let backgroundBlur = "kore.appearance.advanced.backgroundBlur"
        static let glassCornerRadius = "kore.appearance.advanced.glassCornerRadius"
        static let tintStrength = "kore.appearance.advanced.tintStrength"
    }

    /// 0 = default balanced Glass, up to 0.85 = highly translucent.
    @Published var windowTransparency: Double {
        didSet { UserDefaults.standard.set(windowTransparency, forKey: Keys.windowTransparency) }
    }
    /// 0..1 veil/blur softness multiplier.
    @Published var backgroundBlur: Double {
        didSet { UserDefaults.standard.set(backgroundBlur, forKey: Keys.backgroundBlur) }
    }
    /// Override pane corner radius (6...24 pt, 0 = density default).
    @Published var glassCornerRadius: Double {
        didSet { UserDefaults.standard.set(glassCornerRadius, forKey: Keys.glassCornerRadius) }
    }
    /// 0..1 theme tint saturation over glass.
    @Published var tintStrength: Double {
        didSet { UserDefaults.standard.set(tintStrength, forKey: Keys.tintStrength) }
    }

    init() {
        let defaults = UserDefaults.standard
        windowTransparency = defaults.object(forKey: Keys.windowTransparency) as? Double ?? 0.12
        backgroundBlur = defaults.object(forKey: Keys.backgroundBlur) as? Double ?? 0.5
        glassCornerRadius = defaults.object(forKey: Keys.glassCornerRadius) as? Double ?? 14
        tintStrength = defaults.object(forKey: Keys.tintStrength) as? Double ?? 0.25
    }

    func reset() {
        windowTransparency = 0.12
        backgroundBlur = 0.5
        glassCornerRadius = 14
        tintStrength = 0.25
    }
}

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

    @MainActor static func vtTheme(_ scheme: ColorScheme) -> KoreVTTheme {
        KoreThemeSelectionStore.shared.activePreset(for: scheme).vtTheme
    }

    /// The cursor & selection colours of the active theme preset.
    @MainActor static func renderTheme(_ scheme: ColorScheme) -> KoreRenderTheme {
        let preset = KoreThemeSelectionStore.shared.activePreset(for: scheme)
        return KoreRenderTheme(cursorColor: preset.cursorColor, selectionColor: preset.selectionColor)
    }

    /// The card's terminal area. In Glass it is drawn at
    /// `PaneFill.cardOpacity`.
    @MainActor static func terminalFill(_ scheme: ColorScheme, glass: Bool) -> Color {
        let preset = KoreThemeSelectionStore.shared.activePreset(for: scheme)
        if preset.id == "kore-light" { return .white }
        if preset.id == "kore-dark" {
            return glass ? glassTerminalFill : color(KoreVTTheme.kore.background)
        }
        return color(preset.vtTheme.background)
    }

    /// Dark Glass: a lifted, slightly blue grey (rgb 18,21,26), because at
    /// half opacity Kore's near-black terminal colour left the card darker
    /// than Rex's (13 vs 17 over black).
    static let glassTerminalFill = Color(red: 18 / 255, green: 21 / 255, blue: 26 / 255)

    /// The header band: the terminal's colour, as in Rex.
    @MainActor static func headerFill(_ scheme: ColorScheme, glass: Bool) -> Color {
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

    /// The grid recoloured into the active theme preset for `scheme`.
    @MainActor static func recolor(_ grid: KoreTerminalGrid, for scheme: ColorScheme) -> KoreTerminalGrid {
        let preset = KoreThemeSelectionStore.shared.activePreset(for: scheme)
        guard preset.id != "kore-dark" else { return grid }
        var out = grid
        // Distinct identity per theme preset so the Metal renderer redraws on theme switch.
        if out.sourceID != 0 {
            let salt = UInt64(bitPattern: Int64(preset.id.hashValue)) ^ lightSourceSalt
            out.sourceID ^= (salt == 0 ? lightSourceSalt : salt)
        }
        let target = preset.vtTheme
        let dark = KoreVTTheme.kore
        if key(out.defaultBackground) == key(dark.background) { out.defaultBackground = target.background }
        if key(out.defaultForeground) == key(dark.foreground) { out.defaultForeground = target.foreground }
        var map: [UInt32: KoreANSIColor] = [:]
        for (index, color) in dark.palette.enumerated() where index < target.palette.count {
            map[key(color)] = target.palette[index]
        }
        for index in out.cells.indices {
            let style = out.cells[index].style
            let fg = style.foreground.flatMap { map[key($0)] }
            let bg = style.background.flatMap { map[key($0)] }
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
