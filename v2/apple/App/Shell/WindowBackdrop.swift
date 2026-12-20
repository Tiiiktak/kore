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
    @ObservedObject private var advanced = KoreAdvancedAppearanceStore.shared
    @ObservedObject private var settings = KoreSettingsWindowController.shared.store
    @ObservedObject private var themes = KoreThemeSelectionStore.shared
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    var toolbarLayout: String = "left"
    var sidebarShown: Bool? = nil
    var sidebarWidthOverride: CGFloat? = nil

    private var resolvedSidebarWidth: CGFloat {
        sidebarWidthOverride ?? shell.sidebarWidth
    }

    private var effectiveSideEdge: SidebarEdge {
        let visible = sidebarShown ?? shell.sidebarVisible
        guard visible else { return .none }
        switch toolbarLayout {
        case "right": return .right
        case "above", "below": return .none
        default: return .left
        }
    }

    enum SidebarEdge: Equatable { case none, left, right }

    var body: some View {
        if style == .glass, !reduceTransparency {
            let tuning = GlassTuning(scheme, blur: advanced.backgroundBlur, transparency: advanced.windowTransparency)
            let tintColor: NSColor? = settings.bool(forKey: "interface.appearance.tint")
                ? NSColor(PaneTheme.terminalFill(scheme, glass: true)).withAlphaComponent(advanced.tintStrength * 0.45)
                : nil
            let edge = effectiveSideEdge
            ZStack {
                BatchedWindowGlassBackdrop(
                    sidebarEdge: edge,
                    sidebarWidth: resolvedSidebarWidth,
                    tintColor: tintColor
                )
                LuminousGlassBackdrop(intensity: 0.85, ignoresSafeArea: true)
                    .opacity(tuning.canvasVeil)
                if edge != .none {
                    HStack(spacing: 0) {
                        if edge == .right { Color.clear }
                        tuning.sidebarTone.opacity(max(0, tuning.sidebarVeil - tuning.canvasVeil * 0.45))
                            .frame(width: resolvedSidebarWidth)
                        if edge == .left { Color.clear }
                    }
                    .allowsHitTesting(false)
                }
            }
        } else {
            LuminousGlassBackdrop(ignoresSafeArea: true)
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

    init(_ scheme: ColorScheme, blur: Double = 0.5, transparency: Double = 0.12) {
        let dark = scheme == .dark
        let prefix = dark ? "KoreDark" : "Kore"
        let baseSidebarVeil = Self.tuning(prefix + "SidebarVeil", dark ? 0.71 : 0.64)
        let baseCanvasVeil = Self.tuning(prefix + "CanvasVeil", dark ? 0.75 : 0.69)
        // Map user sliders smoothly around Rex's calibrated defaults.
        let veilScale = max(0.22, min(1.15, (1.0 - (transparency - 0.12) * 0.85) * (0.85 + blur * 0.3)))
        sidebarTone = Self.grey(Self.tuning(prefix + "SidebarTone", dark ? 16 : 255))
        sidebarVeil = min(0.95, baseSidebarVeil * veilScale)
        sidebarSaturation = Self.tuning(prefix + "SidebarSaturation", dark ? 0.3 : 0.4)
        canvasTone = Self.grey(Self.tuning(prefix + "CanvasGrey", dark ? 11 : 229))
        canvasVeil = min(0.95, baseCanvasVeil * veilScale)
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

/// Official AppKit Liquid Glass container (`NSGlassEffectContainerView` on
/// macOS 26+) batching the sidebar and canvas `NSGlassEffectView`s into a
/// single GPU pass, with a clean `NSVisualEffectView` fallback on macOS 15.
private struct BatchedWindowGlassBackdrop: NSViewRepresentable {
    let sidebarEdge: WindowBackdrop.SidebarEdge
    let sidebarWidth: CGFloat
    let tintColor: NSColor?

    func makeNSView(context: Context) -> ContainerHost {
        let host = ContainerHost()
        host.configure(sidebarEdge: sidebarEdge, sidebarWidth: sidebarWidth, tintColor: tintColor)
        return host
    }

    func updateNSView(_ view: ContainerHost, context: Context) {
        view.configure(sidebarEdge: sidebarEdge, sidebarWidth: sidebarWidth, tintColor: tintColor)
    }

    final class ContainerHost: NSView {
        private let glassContainer = KorePaneGlassContainerView()
        private let sidebarSurface: NSView
        private let canvasSurface: NSView
        private var sidebarEdge: WindowBackdrop.SidebarEdge = .left
        private var sidebarWidth: CGFloat = ShellMetrics.sidebarWidth
        private var lastTintColor: NSColor?
        private var hasConfigured = false

        override init(frame frameRect: NSRect) {
            if #available(macOS 26.0, *) {
                let s = NSGlassEffectView()
                s.style = .regular
                s.cornerRadius = 0
                let c = NSGlassEffectView()
                c.style = .regular
                c.cornerRadius = 0
                sidebarSurface = s
                canvasSurface = c
            } else {
                let s = NSVisualEffectView()
                s.material = .sidebar
                s.blendingMode = .behindWindow
                s.state = .followsWindowActiveState
                let c = NSVisualEffectView()
                c.material = .underWindowBackground
                c.blendingMode = .behindWindow
                c.state = .followsWindowActiveState
                sidebarSurface = s
                canvasSurface = c
            }
            super.init(frame: frameRect)
            glassContainer.frame = bounds
            glassContainer.autoresizingMask = [.width, .height]
            addSubview(glassContainer)
            glassContainer.contentView.addSubview(sidebarSurface)
            glassContainer.contentView.addSubview(canvasSurface)
        }

        required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

        func configure(sidebarEdge: WindowBackdrop.SidebarEdge, sidebarWidth: CGFloat, tintColor: NSColor?) {
            let tintChanged = !Self.colorsEqual(lastTintColor, tintColor)
            let layoutChanged = !hasConfigured || self.sidebarEdge != sidebarEdge || abs(self.sidebarWidth - sidebarWidth) > 0.25
            guard layoutChanged || tintChanged else { return }
            hasConfigured = true
            self.sidebarEdge = sidebarEdge
            self.sidebarWidth = sidebarWidth
            self.lastTintColor = tintColor
            let hideSidebar = (sidebarEdge == .none)
            if sidebarSurface.isHidden != hideSidebar {
                sidebarSurface.isHidden = hideSidebar
            }
            if tintChanged, #available(macOS 26.0, *) {
                (sidebarSurface as? NSGlassEffectView)?.tintColor = tintColor
                (canvasSurface as? NSGlassEffectView)?.tintColor = tintColor
            }
            if layoutChanged {
                needsLayout = true
            }
        }

        override func layout() {
            super.layout()
            // Sync container & contentView frames before placing glass surfaces so we never
            // compute frames against stale `.zero` or pre-resize `contentView.bounds` (#31).
            let rect = bounds
            if glassContainer.frame != rect {
                glassContainer.frame = rect
            }
            glassContainer.layoutSubtreeIfNeeded()
            if glassContainer.contentView.frame != rect {
                glassContainer.contentView.frame = rect
            }
            let w = min(max(0, sidebarWidth), rect.width)
            let targetSidebar: NSRect
            let targetCanvas: NSRect
            switch sidebarEdge {
            case .left:
                targetSidebar = NSRect(x: 0, y: 0, width: w, height: rect.height)
                targetCanvas = NSRect(x: w, y: 0, width: max(0, rect.width - w), height: rect.height)
            case .right:
                let canvasW = max(0, rect.width - w)
                targetCanvas = NSRect(x: 0, y: 0, width: canvasW, height: rect.height)
                targetSidebar = NSRect(x: canvasW, y: 0, width: w, height: rect.height)
            case .none:
                targetSidebar = .zero
                targetCanvas = rect
            }
            if sidebarSurface.frame != targetSidebar {
                sidebarSurface.frame = targetSidebar
            }
            if canvasSurface.frame != targetCanvas {
                canvasSurface.frame = targetCanvas
            }
        }

        private static func colorsEqual(_ lhs: NSColor?, _ rhs: NSColor?) -> Bool {
            switch (lhs, rhs) {
            case (nil, nil): return true
            case let (a?, b?): return a == b
            default: return false
            }
        }
    }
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
    var cornerRadiusOverride: CGFloat?

    /// The card fill's opacity in `scheme`: the pane tint opacity, scaled
    /// so the default 0.88 gives the measured 0.6 / 0.5.
    func cardOpacity(_ scheme: ColorScheme) -> Double {
        guard terminalIsClear else { return opacity }
        return opacity * (scheme == .dark ? 0.5 : 0.6) / 0.88
    }

    static let opaque = PaneFill(opacity: 1, terminalIsClear: false, cornerRadiusOverride: nil)

    static func resolve(style: KoreAppearanceStyle, reduceTransparency: Bool,
                        appearance: KoreAdvancedAppearance = KoreAdvancedAppearance(),
                        cornerRadiusOverride: CGFloat? = nil) -> PaneFill {
        guard style == .glass, !reduceTransparency else {
            return PaneFill(opacity: 1, terminalIsClear: false, cornerRadiusOverride: cornerRadiusOverride)
        }
        return PaneFill(opacity: appearance.paneTintOpacity, terminalIsClear: true, cornerRadiusOverride: cornerRadiusOverride)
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
