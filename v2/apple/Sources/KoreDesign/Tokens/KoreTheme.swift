import SwiftUI

/// sRGB hex tokens from docs/LIQUID_GLASS_DESIGN.md §3.1 (`0xRRGGBB`).
/// The light values are measured from Rex iOS screenshots; several dark values are
/// unverified Kore proposals (marked in the doc).
public enum KorePalette {
    public static let groupedCanvasLight: UInt32 = 0xF2F2F7
    public static let groupedCanvasDark: UInt32 = 0x000000
    public static let sidebarLight: UInt32 = 0xF2F2F7
    public static let sidebarDark: UInt32 = 0x111215
    public static let cardLight: UInt32 = 0xFFFFFF
    public static let cardDark: UInt32 = 0x1C1C1E
    public static let terminalLight: UInt32 = 0xFFFFFF
    public static let terminalDark: UInt32 = 0x0E1117
    public static let rowSelectedLight: UInt32 = 0xDCDCE2
    public static let rowSelectedDark: UInt32 = 0x2C2C2E
    public static let hairlineLight: UInt32 = 0xE5E5EA
    public static let textPrimaryLight: UInt32 = 0x1C1C1E
    public static let textPrimaryDark: UInt32 = 0xFFFFFF
    public static let textSecondaryLight: UInt32 = 0x636366
    public static let textSecondaryDark: UInt32 = 0xD1D1D6
    public static let textTertiary: UInt32 = 0x8E8E93
    public static let accent: UInt32 = 0x007AFF
    public static let ctaFill: UInt32 = 0x0066FF
}

public extension Color {
    /// Creates an sRGB color from a `0xRRGGBB` token.
    init(koreHex hex: UInt32, opacity: Double = 1) {
        self.init(
            .sRGB,
            red: Double((hex >> 16) & 0xFF) / 255,
            green: Double((hex >> 8) & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255,
            opacity: opacity
        )
    }
}

public struct KoreTheme: Sendable, Equatable {
    public var id: String
    public var name: String
    public var isDark: Bool
    public var canvasBackground: Color
    public var sidebarBackground: Color
    public var paneBackground: Color
    public var cardBackground: Color
    public var rowSelectedBackground: Color
    public var divider: Color
    public var activePaneBorder: Color
    public var primaryText: Color
    public var secondaryText: Color
    public var tertiaryText: Color
    public var accent: Color
    /// 0.0 = opaque. The upper bound of Rex's slider is unverified.
    public var windowTransparency: Double
    /// Kore flag for "Glass Pane Material" (Rex: `PaneGlassMaterial`).
    public var paneGlassMaterial: Bool

    public init(
        id: String, name: String, isDark: Bool,
        canvasBackground: Color, sidebarBackground: Color, paneBackground: Color,
        cardBackground: Color, rowSelectedBackground: Color, divider: Color,
        activePaneBorder: Color, primaryText: Color, secondaryText: Color,
        tertiaryText: Color, accent: Color,
        windowTransparency: Double = 0, paneGlassMaterial: Bool = false
    ) {
        self.id = id
        self.name = name
        self.isDark = isDark
        self.canvasBackground = canvasBackground
        self.sidebarBackground = sidebarBackground
        self.paneBackground = paneBackground
        self.cardBackground = cardBackground
        self.rowSelectedBackground = rowSelectedBackground
        self.divider = divider
        self.activePaneBorder = activePaneBorder
        self.primaryText = primaryText
        self.secondaryText = secondaryText
        self.tertiaryText = tertiaryText
        self.accent = accent
        self.windowTransparency = windowTransparency
        self.paneGlassMaterial = paneGlassMaterial
    }

    /// Kore's pane tint opacity: `clamp(1 - windowTransparency, 0.08, 0.88)`.
    /// This formula is a Kore choice, not a measured Rex value.
    public static func paneTintOpacity(windowTransparency: Double) -> Double {
        max(0.08, min(0.88, 1.0 - windowTransparency))
    }

    public func paneGlassTint() -> Color {
        paneBackground.opacity(Self.paneTintOpacity(windowTransparency: windowTransparency))
    }
}

public extension KoreTheme {
    /// Light theme built from the Rex iOS "Merino Light" screenshot measurements.
    static let merinoLight = KoreTheme(
        id: "merino-light",
        name: "Merino Light",
        isDark: false,
        canvasBackground: Color(koreHex: KorePalette.groupedCanvasLight),
        sidebarBackground: Color(koreHex: KorePalette.sidebarLight),
        paneBackground: Color(koreHex: KorePalette.terminalLight),
        cardBackground: Color(koreHex: KorePalette.cardLight),
        rowSelectedBackground: Color(koreHex: KorePalette.rowSelectedLight),
        divider: Color(koreHex: KorePalette.hairlineLight),
        activePaneBorder: Color(koreHex: KorePalette.accent),
        primaryText: Color(koreHex: KorePalette.textPrimaryLight),
        secondaryText: Color(koreHex: KorePalette.textSecondaryLight),
        tertiaryText: Color(koreHex: KorePalette.textTertiary),
        accent: Color(koreHex: KorePalette.accent)
    )

    /// Kore dark fallback theme (not a named Rex theme).
    static let koreDark = KoreTheme(
        id: "kore-dark",
        name: "Kore Dark",
        isDark: true,
        canvasBackground: Color(koreHex: KorePalette.groupedCanvasDark),
        sidebarBackground: Color(koreHex: KorePalette.sidebarDark),
        paneBackground: Color(koreHex: KorePalette.terminalDark),
        cardBackground: Color(koreHex: KorePalette.cardDark),
        rowSelectedBackground: Color(koreHex: KorePalette.rowSelectedDark),
        divider: Color.white.opacity(0.08),
        activePaneBorder: Color(koreHex: KorePalette.accent),
        primaryText: Color(koreHex: KorePalette.textPrimaryDark),
        secondaryText: Color(koreHex: KorePalette.textSecondaryDark),
        tertiaryText: Color(koreHex: KorePalette.textTertiary),
        accent: Color(koreHex: KorePalette.accent)
    )
}
