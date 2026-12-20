#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign

/// The workspace window's backdrop, behind the sidebar and the pane cards.
///
/// Glass: an AppKit `NSGlassEffectView` filling a non-opaque window, so the
/// desktop and the windows behind show through, blurred and refracted, as
/// in Rex (`SuperWindowGlassStyle`). On macOS 15 an `NSVisualEffectView`
/// blending behind the window stands in. Classic, or Reduce Transparency:
/// the opaque canvas Rex draws (rgb 249,249,249 in light mode).
///
/// Measured over a striped backdrop window, Rex's Glass sidebar takes on
/// the colour behind it (245,238,235 over 127,70,43 brown; 237,240,231
/// over 172,215,98 green). Untinted `NSGlassEffectView` with the canvas at
/// 82% over it gives 251,241,236 and 242,249,233 there. Tinting the glass
/// itself instead either keeps too much colour or washes out to white
/// (`research/rex-ui-compare/kore-1[0-3]-*.png`).
///
/// Rex's Glass canvas behind the pane cards is darker and less coloured
/// than its sidebar, so the backdrop has two parts: the sidebar's veil, and
/// right of it a mostly desaturated glass under a grey veil.
///
/// The veils come from averaging Rex and Kore over solid black, white and
/// blue (rgb 32,96,192) backdrop windows (Dec 2026, macOS 27). Rex Light:
/// sidebar 212 / 255 / (223,228,237), canvas gaps about 202 / 237 /
/// (212,216,224). The bare `NSGlassEffectView` gives 136 / 254 /
/// (145,188,255), so `out = veil * tone + (1 - veil) * glass` solves to a
/// white veil of 0.64 on the sidebar (glass at 40% saturation) and a 229
/// grey at 0.69 on the canvas (30% saturation). Rex Dark: sidebar 21 / 48,
/// gaps 16 / 39, which solve to tone 16 at 0.71 and tone 11 at 0.75 over
/// the dark glass (32 / 124).
struct WindowBackdrop: View {
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    var body: some View {
        if style == .glass, !reduceTransparency {
            let tuning = GlassTuning(scheme)
            HStack(spacing: 0) {
                if shell.sidebarVisible {
                    ZStack {
                        GlassBackdropRepresentable().saturation(tuning.sidebarSaturation)
                        tuning.sidebarTone.opacity(tuning.sidebarVeil)
                    }
                    .frame(width: shell.sidebarWidth)
                }
                ZStack {
                    GlassBackdropRepresentable().saturation(tuning.canvasSaturation)
                    tuning.canvasTone.opacity(tuning.canvasVeil)
                }
            }
        } else {
            ShellColors.canvas(scheme)
        }
    }
}

/// The Glass backdrop's veils for one colour scheme (see `WindowBackdrop`).
struct GlassTuning {
    var sidebarTone: Color
    var sidebarVeil: Double
    var sidebarSaturation: Double
    var canvasTone: Color
    var canvasVeil: Double
    var canvasSaturation: Double

    init(_ scheme: ColorScheme) {
        let dark = scheme == .dark
        let prefix = dark ? "KoreDark" : "Kore"
        sidebarTone = Self.grey(Self.tuning(prefix + "SidebarTone", dark ? 16 : 255))
        sidebarVeil = Self.tuning(prefix + "SidebarVeil", dark ? 0.71 : 0.64)
        sidebarSaturation = Self.tuning(prefix + "SidebarSaturation", dark ? 0.3 : 0.4)
        canvasTone = Self.grey(Self.tuning(prefix + "CanvasGrey", dark ? 11 : 229))
        canvasVeil = Self.tuning(prefix + "CanvasVeil", dark ? 0.75 : 0.69)
        canvasSaturation = Self.tuning(prefix + "CanvasSaturation", 0.3)
    }

    private static func grey(_ level: Double) -> Color {
        Color(red: level / 255, green: level / 255, blue: level / 255)
    }

    /// Debug builds take, for example, `-KoreCanvasVeil 0.7` or
    /// `-KoreDarkSidebarVeil 0.7` for measuring against Rex.
    private static func tuning(_ key: String, _ value: Double) -> Double {
        #if DEBUG
        if UserDefaults.standard.object(forKey: key) != nil { return UserDefaults.standard.double(forKey: key) }
        #endif
        return value
    }
}

private struct GlassBackdropRepresentable: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView {
        if #available(macOS 26.0, *) {
            let glass = NSGlassEffectView()
            glass.style = .regular
            glass.cornerRadius = 0
            return glass
        }
        let visual = NSVisualEffectView()
        visual.material = .underWindowBackground
        visual.blendingMode = .behindWindow
        visual.state = .followsWindowActiveState
        return visual
    }

    func updateNSView(_ view: NSView, context: Context) {}
}

/// How a pane card is filled for the current interface style.
///
/// Rex: "Glass panes blend the theme background colors". In Glass the
/// card is the terminal background at `KoreAdvancedAppearance`'s pane tint
/// opacity over the window glass, and the terminal draws its default
/// background clear, so the glass shows through the whole pane. Cells a
/// program colours stay opaque.
///
/// Rex's Glass cards pass more of the backdrop than the pane tint opacity
/// alone: over black, white and blue backdrops its Light cards measured
/// 230 / 255 / (236,239,245) and its Dark cards 17 / 29 / (19,24,32). Over
/// Kore's canvas that is a white card at about 0.6 (Light, giving 233 /
/// 248) and `PaneTheme.glassTerminalFill` at 0.5 (Dark, giving 17 / 28),
/// which `cardOpacity` reaches at the default tint.
struct PaneFill: Equatable {
    var opacity: Double
    var terminalIsClear: Bool

    /// The card fill's opacity in `scheme`: the pane tint opacity, scaled
    /// so the default 0.88 gives the measured 0.6 / 0.5.
    func cardOpacity(_ scheme: ColorScheme) -> Double {
        guard terminalIsClear else { return opacity }
        return opacity * (scheme == .dark ? 0.5 : 0.6) / 0.88
    }

    static let opaque = PaneFill(opacity: 1, terminalIsClear: false)

    static func resolve(style: KoreAppearanceStyle, reduceTransparency: Bool,
                        appearance: KoreAdvancedAppearance = KoreAdvancedAppearance()) -> PaneFill {
        guard style == .glass, !reduceTransparency else { return .opaque }
        return PaneFill(opacity: appearance.paneTintOpacity, terminalIsClear: true)
    }
}

private struct PaneFillKey: EnvironmentKey {
    static let defaultValue = PaneFill.opaque
}

extension EnvironmentValues {
    var korePaneFill: PaneFill {
        get { self[PaneFillKey.self] }
        set { self[PaneFillKey.self] = newValue }
    }
}
#endif
