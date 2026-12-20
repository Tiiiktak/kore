import SwiftUI
import KoreDesign

/// Rex 1.0.1 main window geometry, measured from a 2x capture of Rex.app
/// in light mode, Glass style, vertical-left sidebar (see the Rex research
/// notes, `main-window-metrics.md`). Values are points.
enum ShellMetrics {
    /// Sidebar width matching Web workbench (`DEFAULT_W = 264`, `MIN_W = 228`, `MAX_W = 420`).
    static let sidebarWidth: CGFloat = 264
    static let sidebarMinWidth: CGFloat = 228
    static let sidebarMaxWidth: CGFloat = 420
    /// Gap between the window edge and the pane card, top and bottom.
    static let cardInset: CGFloat = 8
    /// Pane card corner radius (inset rounded Liquid Glass terminal cards).
    static let cardRadius: CGFloat = 14
    /// Traffic lights sit at window y = 18..34 pt (bottom edge at 34 pt); keeping a
    /// dedicated 42 pt top drag strip ensures 8 pt breathing clearance below window buttons.
    static let titlebarRowHeight: CGFloat = 42
    static let trafficLightsWidth: CGFloat = 80
    /// Sidebar rows: 32 pt pitch.
    static let rowHeight: CGFloat = 30
    static let rowSpacing: CGFloat = 4
    static let rowRadius: CGFloat = 10
    static let footerHeight: CGFloat = 46

    /// Card inset, gutter and header height by density.
    static func gutter(_ density: KorePaneDensity) -> CGFloat { density.splitGutter }
    static func headerHeight(_ density: KorePaneDensity) -> CGFloat { density.paneHeaderHeight }
}

/// Light-mode colours measured from the same capture; dark mode uses the
/// theme's values, plus Rex-calibrated quiet chrome and semantic status tokens.
enum ShellColors {
    /// Semantic working/running status blue (replaces scattered hardcoded RGB literals).
    static let workingAccent = Color(red: 74 / 255, green: 123 / 255, blue: 255 / 255)

    static func canvas(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color(koreHex: 0x0D0E12) : Color(koreHex: 0xF5F5F7)
    }
    static func cardBorder(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.09) : Color(red: 221 / 255, green: 221 / 255, blue: 223 / 255)
    }
    static func cardSurface(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color(koreHex: 0x131418).opacity(0.92) : Color.white.opacity(0.94)
    }
    static func selectedRow(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.065)
    }
    static func selectedRowBorder(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.11) : Color.black.opacity(0.08)
    }
    /// Rex quiet borderless chrome inside glass sidebars (`control` ~2-3%, `hover` ~5%, `pressed` ~8%).
    static func chromeControl(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.035) : Color.black.opacity(0.025)
    }
    static func chromeHover(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.065) : Color.black.opacity(0.05)
    }
    static func chromePressed(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.08)
    }
    static func fieldSurface(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.055) : Color.black.opacity(0.04)
    }
}
