import SwiftUI
import KoreDesign

/// Rex 1.0.1 main window geometry, measured from a 2x capture of Rex.app
/// in light mode, Glass style, vertical-left sidebar (see the Rex research
/// notes, `main-window-metrics.md`). Values are points.
enum ShellMetrics {
    /// Sidebar width from the window's left edge to the pane card.
    static let sidebarWidth: CGFloat = 240
    static let sidebarMinWidth: CGFloat = 180
    static let sidebarMaxWidth: CGFloat = 420
    /// Gap between the window edge and the pane card, top and bottom.
    static let cardInset: CGFloat = 8
    /// Pane card corner radius (measured ~8.5 pt).
    static let cardRadius: CGFloat = 8.5
    /// Traffic lights sit on a row centred 25 pt from the top; the sidebar's
    /// own buttons share that row, right of the lights.
    static let titlebarRowHeight: CGFloat = 50
    static let trafficLightsWidth: CGFloat = 80
    /// Sidebar rows: 32 pt pitch.
    static let rowHeight: CGFloat = 28
    static let rowSpacing: CGFloat = 4
    static let rowRadius: CGFloat = 7
    static let footerHeight: CGFloat = 40

    /// Card inset, gutter and header height by density. Comfortable is
    /// measured; Compact follows KoreDesign's proposal.
    static func gutter(_ density: KorePaneDensity) -> CGFloat { density.splitGutter }
    static func headerHeight(_ density: KorePaneDensity) -> CGFloat { density.paneHeaderHeight }
}

/// Light-mode colours measured from the same capture; dark mode uses the
/// theme's values.
enum ShellColors {
    static func canvas(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color(white: 0.11) : Color(red: 249 / 255, green: 249 / 255, blue: 249 / 255)
    }
    static func cardBorder(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.09) : Color(red: 221 / 255, green: 221 / 255, blue: 223 / 255)
    }
    static func selectedRow(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.06)
    }
}
