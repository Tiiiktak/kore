#if os(macOS)
import AppKit
import SwiftUI

/// AppKit sidebar backdrop view matching Rex's Settings sidebar material
/// (`SettingsSidebarNativeMaterial`, docs/LIQUID_GLASS_DESIGN.md §2.10):
/// - macOS 26+ in Glass style (Reduce Transparency off): `NSGlassEffectView` (`.regular`).
/// - macOS 15 or Classic style: `NSVisualEffectView` with `.sidebar` material.
/// - Reduce Transparency on: solid opaque `opaqueColor` fill.
@MainActor
public final class KoreSidebarBackdropHostView: NSView {
    public enum Mode: Equatable {
        case glass
        case sidebarMaterial
        case opaque
    }

    public var appearanceStyle: KoreAppearanceStyle = .glass {
        didSet { if oldValue != appearanceStyle { update() } }
    }
    public var tintColor: NSColor? {
        didSet { applyStyle() }
    }
    public var opaqueColor: NSColor = .windowBackgroundColor {
        didSet { applyStyle() }
    }

    var accessibilityOptionsProvider: @MainActor () -> KoreAccessibilityDisplayOptions = { .current() } {
        didSet { update() }
    }
    var glassAvailable: Bool = KoreGlassSupport.isAvailable {
        didSet { update() }
    }

    public private(set) var activeMode: Mode?

    private var backdropView: NSView?

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        commonInit()
    }

    public required init?(coder: NSCoder) {
        super.init(coder: coder)
        commonInit()
    }

    private func commonInit() {
        wantsLayer = true
        NSWorkspace.shared.notificationCenter.addObserver(
            self,
            selector: #selector(accessibilityDidChange(_:)),
            name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil
        )
        update()
    }

    @objc private func accessibilityDidChange(_ note: Notification) {
        update()
    }

    public override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        applyStyle()
    }

    private static var osHasGlass: Bool {
        if #available(macOS 26.0, *) { return true } else { return false }
    }

    private func update() {
        let options = accessibilityOptionsProvider()
        let resolved = KoreResolvedAppearance.resolve(
            requested: appearanceStyle,
            reduceTransparency: options.reduceTransparency,
            glassAvailable: glassAvailable
        )
        let target: Mode
        if resolved.usesOpaqueSurfaces {
            target = .opaque
        } else if resolved.usesGlass && Self.osHasGlass {
            target = .glass
        } else {
            target = .sidebarMaterial
        }

        if target != activeMode {
            activeMode = target
            rebuildBackdrop(for: target)
        }
        applyStyle()
    }

    private func rebuildBackdrop(for mode: Mode) {
        backdropView?.removeFromSuperview()
        backdropView = nil

        switch mode {
        case .glass:
            if #available(macOS 26.0, *) {
                let glass = NSGlassEffectView(frame: bounds)
                glass.style = .regular
                glass.autoresizingMask = [.width, .height]
                addSubview(glass)
                backdropView = glass
            }
        case .sidebarMaterial:
            let visual = NSVisualEffectView(frame: bounds)
            visual.material = .sidebar
            visual.blendingMode = .behindWindow
            visual.state = .followsWindowActiveState
            visual.autoresizingMask = [.width, .height]
            addSubview(visual)
            backdropView = visual
        case .opaque:
            break
        }
    }

    private func applyStyle() {
        guard let activeMode else { return }
        switch activeMode {
        case .glass:
            layer?.backgroundColor = nil
            if #available(macOS 26.0, *), let glass = backdropView as? NSGlassEffectView {
                glass.tintColor = tintColor
                glass.style = .regular
            }
        case .sidebarMaterial:
            layer?.backgroundColor = nil
        case .opaque:
            effectiveAppearance.performAsCurrentDrawingAppearance {
                layer?.backgroundColor = opaqueColor.cgColor
            }
        }
    }
}

/// SwiftUI wrapper around `KoreSidebarBackdropHostView` for the macOS Settings sidebar.
public struct KoreSidebarBackdrop: NSViewRepresentable {
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.koreTheme) private var theme

    private let tintTheme: Bool

    public init(tintTheme: Bool = false) {
        self.tintTheme = tintTheme
    }

    public func makeNSView(context: Context) -> KoreSidebarBackdropHostView {
        let view = KoreSidebarBackdropHostView(frame: .zero)
        configure(view)
        return view
    }

    public func updateNSView(_ view: KoreSidebarBackdropHostView, context: Context) {
        configure(view)
    }

    private func configure(_ view: KoreSidebarBackdropHostView) {
        view.appearanceStyle = style
        view.opaqueColor = NSColor(theme.sidebarBackground)
        view.tintColor = tintTheme ? NSColor(theme.sidebarBackground.opacity(0.12)) : nil
    }
}
#endif
