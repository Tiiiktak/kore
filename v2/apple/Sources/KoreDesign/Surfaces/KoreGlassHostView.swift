#if os(macOS)
import AppKit

/// AppKit pane backdrop: `NSGlassEffectView` on macOS 26+, `NSVisualEffectView` on macOS 15
/// or in Classic mode, and an opaque layer under Reduce Transparency.
@MainActor
public final class KorePaneGlassHostView: NSView {
    private var glassView: NSView?          // NSGlassEffectView on macOS 26+
    private var classicEffectView: NSVisualEffectView?
    private let contentContainer = NSView() // always owns the Metal terminal + chrome

    public var appearanceStyle: KoreAppearanceStyle = .glass { didSet { rebuildBackdrop() } }
    public var cornerRadius: CGFloat = 14 { didSet { applyStyle() } }
    public var tintColor: NSColor? { didSet { applyStyle() } }
    public var isClearStyle: Bool = false { didSet { applyStyle() } }
    /// Applied only on macOS 27+ (`NSGlassEffectView.effectIsInteractive` is `macos(27.0)`).
    public var isInteractive: Bool = false { didSet { applyStyle() } }

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        commonInit()
    }

    public required init?(coder: NSCoder) {
        super.init(coder: coder)
        commonInit()
    }

    private func commonInit() {
        NSWorkspace.shared.notificationCenter.addObserver(
            self,
            selector: #selector(accessibilityDisplayOptionsDidChange(_:)),
            name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil
        )
        rebuildBackdrop()
    }

    @objc private func accessibilityDisplayOptionsDidChange(_ note: Notification) {
        rebuildBackdrop()
    }

    public func setHostedContent(_ view: NSView) {
        contentContainer.subviews.forEach { $0.removeFromSuperview() }
        view.translatesAutoresizingMaskIntoConstraints = false
        contentContainer.addSubview(view)
        NSLayoutConstraint.activate([
            view.leadingAnchor.constraint(equalTo: contentContainer.leadingAnchor),
            view.trailingAnchor.constraint(equalTo: contentContainer.trailingAnchor),
            view.topAnchor.constraint(equalTo: contentContainer.topAnchor),
            view.bottomAnchor.constraint(equalTo: contentContainer.bottomAnchor),
        ])
    }

    private func pin(_ child: NSView, to parent: NSView) {
        child.translatesAutoresizingMaskIntoConstraints = false
        NSLayoutConstraint.activate([
            child.leadingAnchor.constraint(equalTo: parent.leadingAnchor),
            child.trailingAnchor.constraint(equalTo: parent.trailingAnchor),
            child.topAnchor.constraint(equalTo: parent.topAnchor),
            child.bottomAnchor.constraint(equalTo: parent.bottomAnchor),
        ])
    }

    private func rebuildBackdrop() {
        let resolved = KoreResolvedAppearance.resolve(
            requested: appearanceStyle,
            reduceTransparency: NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency
        )

        glassView?.removeFromSuperview()
        glassView = nil
        classicEffectView?.removeFromSuperview()
        classicEffectView = nil
        contentContainer.removeFromSuperview()
        wantsLayer = true
        layer?.backgroundColor = nil

        if resolved.usesGlass, #available(macOS 26.0, *) {
            let effect = NSGlassEffectView()
            // NSGlassEffectView.h: only `contentView` is guaranteed to be placed inside the glass.
            contentContainer.translatesAutoresizingMaskIntoConstraints = true
            contentContainer.autoresizingMask = [.width, .height]
            effect.contentView = contentContainer
            addSubview(effect)
            pin(effect, to: self)
            glassView = effect
        } else if !resolved.usesOpaqueSurfaces {
            let vev = NSVisualEffectView()
            vev.material = .hudWindow
            vev.blendingMode = .behindWindow
            vev.state = .followsWindowActiveState
            vev.wantsLayer = true
            addSubview(vev)
            pin(vev, to: self)
            vev.addSubview(contentContainer)
            pin(contentContainer, to: vev)
            classicEffectView = vev
        } else {
            // Reduce Transparency: opaque themed layer.
            addSubview(contentContainer)
            pin(contentContainer, to: self)
        }
        applyStyle()
    }

    private func applyStyle() {
        if #available(macOS 26.0, *), let effect = glassView as? NSGlassEffectView {
            effect.cornerRadius = cornerRadius
            effect.tintColor = tintColor
            effect.style = isClearStyle ? .clear : .regular
            if #available(macOS 27.0, *) {
                effect.effectIsInteractive = isInteractive
            }
        } else if let vev = classicEffectView {
            vev.layer?.cornerRadius = cornerRadius
            vev.layer?.masksToBounds = true
            vev.layer?.backgroundColor = tintColor?.cgColor
        } else {
            layer?.cornerRadius = cornerRadius
            layer?.masksToBounds = true
            layer?.backgroundColor = tintColor?.withAlphaComponent(1.0).cgColor
        }
    }
}
#endif
