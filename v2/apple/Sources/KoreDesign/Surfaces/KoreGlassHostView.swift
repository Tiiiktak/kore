#if os(macOS)
import AppKit

/// The accessibility display options `KorePaneGlassHostView` reacts to.
struct KoreAccessibilityDisplayOptions: Equatable {
    var reduceTransparency: Bool
    var increaseContrast: Bool

    @MainActor static func current() -> KoreAccessibilityDisplayOptions {
        let workspace = NSWorkspace.shared
        return KoreAccessibilityDisplayOptions(
            reduceTransparency: workspace.accessibilityDisplayShouldReduceTransparency,
            increaseContrast: workspace.accessibilityDisplayShouldIncreaseContrast
        )
    }
}

/// AppKit backdrop for one live Metal terminal pane (docs/LIQUID_GLASS_DESIGN.md §4.3, §5.1).
///
/// - **Glass**: the hosted content sits in `NSGlassEffectView.contentView`. Used only on macOS 26+,
///   in Glass style, with Reduce Transparency off and `wantsGlassBackdrop == true`. The hosted
///   view's layer is made non-opaque with a clear background so the glass shows, and
///   `contentOpacityDidChange(false)` tells the renderer to clear with alpha 0.
/// - **Fill**: a plain layer-backed view filled with `fillColor` plus a hairline border (Rex's
///   Regular Pane Material). Used in Classic style, on macOS 15 and when `wantsGlassBackdrop` is
///   off. Under Reduce Transparency the fill is always fully opaque.
///
/// The hosted content never leaves the window: a real change moves it between the glass and this
/// view in place, so it keeps first responder and its drawable. Nothing is rebuilt when an input or
/// an accessibility notification leaves the resolved backdrop unchanged.
///
/// Put every pane host inside one `KorePaneGlassContainerView` so pane glass is batched.
@MainActor
public final class KorePaneGlassHostView: NSView {
    enum Backdrop: Equatable {
        case glass
        case fill(opaque: Bool)
    }

    private struct ResolvedState: Equatable {
        var backdrop: Backdrop
        var increaseContrast: Bool
    }

    /// Requested Interface Style.
    public var appearanceStyle: KoreAppearanceStyle = .glass {
        didSet { if oldValue != appearanceStyle { update() } }
    }
    /// Attach glass behind the pane. Feed it from the pane material
    /// (`KoreResolvedAppearance.paneMaterial == .glass`); leave it off to keep the terminal opaque.
    public var wantsGlassBackdrop: Bool = false {
        didSet { if oldValue != wantsGlassBackdrop { update() } }
    }
    /// Pane fill for the non-glass backdrop: the theme's `paneBackground`.
    public var fillColor: NSColor = .windowBackgroundColor { didSet { applyStyle() } }
    /// Fill opacity in Classic style. Ignored under Reduce Transparency, where the fill is opaque.
    public var fillOpacity: CGFloat = 1 { didSet { applyStyle() } }
    /// Hairline border for the non-glass backdrop (Rex: `SurfaceStrokeLayer`).
    public var borderColor: NSColor = .separatorColor { didSet { applyStyle() } }
    public var cornerRadius: CGFloat = 14 { didSet { applyStyle() } }
    /// Glass tint, for example `theme.paneBackground` at `KoreAdvancedAppearance.paneTintOpacity`.
    public var glassTintColor: NSColor? { didSet { applyStyle() } }
    public var isClearStyle: Bool = false { didSet { applyStyle() } }
    /// Applied only on macOS 27+ (`NSGlassEffectView.effectIsInteractive` is `macos(27.0)`).
    public var isInteractive: Bool = false { didSet { applyStyle() } }
    /// Called with `false` when glass is attached and `true` when it is removed. The terminal
    /// renderer should clear with alpha 0 while it is `false`.
    public var contentOpacityDidChange: ((_ isOpaque: Bool) -> Void)?

    /// `false` while glass is attached behind the hosted content.
    public private(set) var hostedContentShouldBeOpaque = true

    // Test seams.
    var accessibilityOptionsProvider: @MainActor () -> KoreAccessibilityDisplayOptions = { .current() } {
        didSet { update() }
    }
    var glassAvailable: Bool = KoreGlassSupport.isAvailable {
        didSet { update() }
    }
    private(set) var rebuildCount = 0
    var currentBackdrop: Backdrop? { state?.backdrop }

    private var glassView: NSView?          // NSGlassEffectView on macOS 26+
    private let contentContainer = NSView() // always owns the Metal terminal + chrome
    private var hostedView: NSView?
    private var hostedViewLayerWasOpaque = true
    private var hostedViewLayerBackground: CGColor?
    private var state: ResolvedState?

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        commonInit()
    }

    /// `fillColor` is the theme's `paneBackground`.
    public convenience init(frame frameRect: NSRect = .zero, fillColor: NSColor) {
        self.init(frame: frameRect)
        self.fillColor = fillColor
    }

    public required init?(coder: NSCoder) {
        super.init(coder: coder)
        commonInit()
    }

    private func commonInit() {
        wantsLayer = true
        contentContainer.frame = bounds
        contentContainer.autoresizingMask = [.width, .height]
        addSubview(contentContainer)
        NSWorkspace.shared.notificationCenter.addObserver(
            self,
            selector: #selector(accessibilityDisplayOptionsDidChange(_:)),
            name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil
        )
        update()
    }

    @objc private func accessibilityDisplayOptionsDidChange(_ note: Notification) {
        update()
    }

    public override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        applyStyle() // re-resolve dynamic system colors
    }

    public func setHostedContent(_ view: NSView) {
        if let old = hostedView, old !== view {
            restoreHostedLayer(old)
            old.removeFromSuperview()
        }
        hostedView = view
        view.wantsLayer = true
        hostedViewLayerWasOpaque = view.layer?.isOpaque ?? true
        hostedViewLayerBackground = view.layer?.backgroundColor
        if view.superview !== contentContainer {
            view.translatesAutoresizingMaskIntoConstraints = false
            contentContainer.addSubview(view)
            NSLayoutConstraint.activate([
                view.leadingAnchor.constraint(equalTo: contentContainer.leadingAnchor),
                view.trailingAnchor.constraint(equalTo: contentContainer.trailingAnchor),
                view.topAnchor.constraint(equalTo: contentContainer.topAnchor),
                view.bottomAnchor.constraint(equalTo: contentContainer.bottomAnchor),
            ])
        }
        applyContentOpacity()
    }

    static func backdrop(for resolved: KoreResolvedAppearance, wantsGlassBackdrop: Bool) -> Backdrop {
        if resolved.paneMaterial == .glass && wantsGlassBackdrop { return .glass }
        return .fill(opaque: resolved.usesOpaqueSurfaces)
    }

    private func update() {
        let options = accessibilityOptionsProvider()
        let resolved = KoreResolvedAppearance.resolve(
            requested: appearanceStyle,
            reduceTransparency: options.reduceTransparency,
            glassAvailable: glassAvailable
        )
        var backdrop = Self.backdrop(for: resolved, wantsGlassBackdrop: wantsGlassBackdrop)
        if backdrop == .glass, !Self.osHasGlass { backdrop = .fill(opaque: false) }
        let newState = ResolvedState(backdrop: backdrop, increaseContrast: options.increaseContrast)
        guard newState != state else { return }
        let structureChanged = (state?.backdrop == .glass) != (backdrop == .glass)
        state = newState
        if structureChanged {
            rebuildBackdrop(glass: backdrop == .glass)
        }
        applyStyle()
    }

    private static var osHasGlass: Bool {
        if #available(macOS 26.0, *) { return true } else { return false }
    }

    /// Moves `contentContainer` between this view and the glass without removing it from the
    /// window. `NSView.addSubview` and `NSGlassEffectView.contentView` both re-parent in place;
    /// `removeFromSuperview` or `contentView = nil` would detach it and drop first responder.
    private func rebuildBackdrop(glass: Bool) {
        rebuildCount += 1
        let responder = window?.firstResponder as? NSView
        let keptResponder = responder.flatMap { $0.isDescendant(of: contentContainer) ? $0 : nil }

        if glass, #available(macOS 26.0, *) {
            let effect = NSGlassEffectView(frame: bounds)
            effect.autoresizingMask = [.width, .height]
            addSubview(effect, positioned: .below, relativeTo: contentContainer)
            contentContainer.frame = effect.bounds
            // NSGlassEffectView.h: only `contentView` is guaranteed to be placed inside the glass.
            effect.contentView = contentContainer
            glassView = effect
        } else {
            let oldGlass = glassView
            contentContainer.frame = bounds
            addSubview(contentContainer)
            // Leave `oldGlass.contentView` alone: clearing it would remove `contentContainer`.
            oldGlass?.removeFromSuperview()
            glassView = nil
        }

        if let keptResponder, let window, window.firstResponder !== keptResponder {
            window.makeFirstResponder(keptResponder)
        }
        applyContentOpacity()
    }

    private func applyContentOpacity() {
        let opaque = state?.backdrop != .glass
        if let view = hostedView {
            if opaque {
                restoreHostedLayer(view)
            } else {
                view.layer?.isOpaque = false
                view.layer?.backgroundColor = NSColor.clear.cgColor
            }
        }
        if opaque != hostedContentShouldBeOpaque {
            hostedContentShouldBeOpaque = opaque
            contentOpacityDidChange?(opaque)
        }
    }

    private func restoreHostedLayer(_ view: NSView) {
        view.layer?.isOpaque = hostedViewLayerWasOpaque
        view.layer?.backgroundColor = hostedViewLayerBackground
    }

    private func applyStyle() {
        guard let state, let layer else { return }
        switch state.backdrop {
        case .glass:
            // Reset everything the fill path sets, so nothing clips or covers the glass.
            layer.backgroundColor = nil
            layer.cornerRadius = 0
            layer.masksToBounds = false
            layer.borderWidth = 0
            layer.borderColor = nil
            if #available(macOS 26.0, *), let effect = glassView as? NSGlassEffectView {
                effect.cornerRadius = cornerRadius
                effect.tintColor = glassTintColor
                effect.style = isClearStyle ? .clear : .regular
                if #available(macOS 27.0, *) {
                    effect.effectIsInteractive = isInteractive
                }
            }
        case .fill(let opaque):
            let fill = fillColor.withAlphaComponent(opaque ? 1 : fillOpacity)
            let border = state.increaseContrast ? NSColor.labelColor.withAlphaComponent(0.45) : borderColor
            effectiveAppearance.performAsCurrentDrawingAppearance {
                layer.backgroundColor = fill.cgColor
                layer.borderColor = border.cgColor
            }
            layer.cornerRadius = cornerRadius
            layer.masksToBounds = true
            layer.borderWidth = state.increaseContrast ? 1 : 0.5
        }
    }
}

/// Wraps the pane split tree. On macOS 26+ the tree sits in an `NSGlassEffectContainerView`
/// `contentView` with `spacing = 0`, which batches the panes' glass without merging it across split
/// gutters (`NSGlassEffectView.h`; docs §5.1). On macOS 15 it is a plain view.
///
/// The wrapper is picked once from the OS, never from the appearance, so a style change never
/// re-parents the split tree. Add the split tree to `contentView`.
@MainActor
public final class KorePaneGlassContainerView: NSView {
    /// Add the split tree (the `KorePaneGlassHostView`s and dividers) here.
    public let contentView = NSView()
    private(set) var glassContainer: NSView?

    public override init(frame frameRect: NSRect = .zero) {
        super.init(frame: frameRect)
        commonInit()
    }

    public required init?(coder: NSCoder) {
        super.init(coder: coder)
        commonInit()
    }

    private func commonInit() {
        contentView.autoresizingMask = [.width, .height]
        if #available(macOS 26.0, *) {
            let container = NSGlassEffectContainerView(frame: bounds)
            container.spacing = 0
            container.autoresizingMask = [.width, .height]
            addSubview(container)
            contentView.frame = container.bounds
            container.contentView = contentView
            glassContainer = container
        } else {
            contentView.frame = bounds
            addSubview(contentView)
        }
    }

    public override func layout() {
        super.layout()
        if let glassContainer {
            if glassContainer.frame != bounds {
                glassContainer.frame = bounds
            }
            if contentView.frame != glassContainer.bounds {
                contentView.frame = glassContainer.bounds
            }
        } else if contentView.frame != bounds {
            contentView.frame = bounds
        }
    }
}
#endif
