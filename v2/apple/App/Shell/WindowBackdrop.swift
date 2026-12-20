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
/// Rex's Light Glass canvas behind the pane cards is a neutral grey
/// (226,226,225 over yellow, 216,216,217 over dark blue, 214,214,215 over
/// purple), about 30 levels darker than its near-white sidebar (252–254),
/// with almost no colour from the backdrop
/// (`research/rex-ui-compare/interaction-inventory.md`, Scenario 9). So in
/// Light Glass the backdrop has two parts: the sidebar's veil, and right of
/// it a desaturated glass under a grey veil.
struct WindowBackdrop: View {
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    var body: some View {
        if style == .glass, !reduceTransparency {
            if scheme == .dark {
                // The glass blurs and lifts what is behind; the canvas laid
                // over it at most of its opacity keeps text contrast and
                // leaves a tinge of the desktop.
                ZStack {
                    GlassBackdropRepresentable()
                    ShellColors.canvas(scheme).opacity(Self.veil(scheme))
                }
            } else {
                HStack(spacing: 0) {
                    if shell.sidebarVisible {
                        ZStack {
                            GlassBackdropRepresentable().saturation(Self.sidebarSaturation)
                            Self.sidebarTone.opacity(Self.veil(scheme))
                        }
                        .frame(width: shell.sidebarWidth)
                    }
                    ZStack {
                        GlassBackdropRepresentable().saturation(0)
                        Self.glassCanvas.opacity(Self.canvasVeil)
                    }
                }
            }
        } else {
            ShellColors.canvas(scheme)
        }
    }
}

extension WindowBackdrop {
    /// Opacity of the canvas over the window glass (the sidebar in Light).
    static func veil(_ scheme: ColorScheme) -> Double {
        scheme == .dark ? 0.78 : tuning("KoreSidebarVeil", 0.96)
    }

    /// Light Glass: the grey behind the pane cards and its opacity over the
    /// desaturated glass.
    static var glassCanvas: Color {
        let grey = tuning("KoreCanvasGrey", 218) / 255
        return Color(red: grey, green: grey, blue: grey)
    }
    static var canvasVeil: Double { tuning("KoreCanvasVeil", 0.86) }
    /// Light Glass sidebar: near-white (Rex 252–254, measured 251)
    /// of the backdrop's colour.
    static var sidebarTone: Color {
        let tone = tuning("KoreSidebarTone", 255) / 255
        return Color(red: tone, green: tone, blue: tone)
    }
    static var sidebarSaturation: Double { tuning("KoreSidebarSaturation", 1) }

    /// Debug builds take `-KoreCanvasGrey 218 -KoreCanvasVeil 0.86
    /// -KoreSidebarVeil 0.9` for measuring against Rex.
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
/// program colours stay opaque. Rex's light pane measured about 93% opaque
/// over a green backdrop (246,250,247 over 120,211,121).
struct PaneFill: Equatable {
    var opacity: Double
    var terminalIsClear: Bool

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
