#if os(macOS)
import AppKit
import SwiftUI

/// Rex's hover hints. Rex doesn't use the system help tags: its tooltips
/// are small windows shown below the control after about 1.5 s, with the
/// title and shortcut ("Hide Sidebar (⌘/)"), and hovering a tab row for
/// about 2 s opens a preview window to the right of the row with the
/// row's full title. Both are borderless panels that never take the mouse
/// or the key focus.
@MainActor
final class HoverHint {
    enum Placement { case below, trailing }

    /// Tooltips for buttons: below the control, after 1.5 s.
    static let tooltip = HoverHint(placement: .below, delay: 1.5)
    /// Tab-row title previews: right of the sidebar, after 2 s.
    static let preview = HoverHint(placement: .trailing, delay: 2.0)

    private let placement: Placement
    private let delay: TimeInterval
    private var panel: NSPanel?
    private var timer: Timer?
    private weak var owner: HintAnchor?
    private var monitor: Any?

    private init(placement: Placement, delay: TimeInterval) {
        self.placement = placement
        self.delay = delay
    }

    func schedule(_ text: String, for anchor: HintAnchor) {
        cancel()
        guard !text.isEmpty else { return }
        owner = anchor
        installMonitor()
        timer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self, weak anchor] _ in
            MainActor.assumeIsolated {
                guard let self, let anchor, self.owner === anchor else { return }
                self.show(text, at: anchor)
            }
        }
    }

    /// Hides the hint. With an anchor, only when the hint is that anchor's.
    func cancel(_ anchor: HintAnchor? = nil) {
        if let anchor, anchor !== owner { return }
        timer?.invalidate()
        timer = nil
        owner = nil
        panel?.orderOut(nil)
        if let parent = panel?.parent { parent.removeChildWindow(panel!) }
    }

    /// A click or key anywhere hides the hint, as a tooltip does.
    private func installMonitor() {
        guard monitor == nil else { return }
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .keyDown, .scrollWheel]) { event in
            MainActor.assumeIsolated {
                HoverHint.tooltip.cancel()
                HoverHint.preview.cancel()
            }
            return event
        }
    }

    private func show(_ text: String, at anchor: HintAnchor) {
        guard let rect = anchor.screenRect, let parent = anchor.view?.window, parent.isVisible,
              parent.isKeyWindow || parent.isMainWindow else { return }
        let panel = self.panel ?? makePanel()
        self.panel = panel
        panel.appearance = parent.effectiveAppearance
        let content: AnyView = placement == .below
            ? AnyView(TooltipBubble(text: text))
            : AnyView(PreviewBubble(text: text))
        let host = NSHostingView(rootView: content)
        host.layoutSubtreeIfNeeded()
        let size = host.fittingSize
        panel.contentView = host
        let screen = parent.screen?.visibleFrame ?? NSScreen.main?.visibleFrame ?? .infinite
        var origin: CGPoint
        switch placement {
        case .below:
            origin = CGPoint(x: rect.midX - size.width / 2, y: rect.minY - 6 - size.height)
        case .trailing:
            // The row spans the sidebar, so this is just right of it,
            // centred on the row.
            origin = CGPoint(x: rect.maxX + 4, y: rect.midY - size.height / 2)
        }
        origin.x = min(max(origin.x, screen.minX + 4), screen.maxX - size.width - 4)
        origin.y = min(max(origin.y, screen.minY + 4), screen.maxY - size.height - 4)
        panel.setFrame(CGRect(origin: origin, size: size), display: true)
        if panel.parent !== parent {
            panel.parent?.removeChildWindow(panel)
            parent.addChildWindow(panel, ordered: .above)
        }
        panel.orderFront(nil)
    }

    private func makePanel() -> NSPanel {
        let panel = NSPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                            backing: .buffered, defer: true)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.ignoresMouseEvents = true
        panel.level = .popUpMenu
        panel.hidesOnDeactivate = true
        panel.isReleasedWhenClosed = false
        panel.collectionBehavior = [.transient, .ignoresCycle]
        panel.setAccessibilityRole(.helpTag)
        return panel
    }
}

private struct TooltipBubble: View {
    let text: String
    var body: some View {
        Text(text)
            .font(.system(size: 12))
            .foregroundStyle(.primary)
            .lineLimit(1)
            .fixedSize()
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Color(nsColor: .windowBackgroundColor)))
            .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Color.primary.opacity(0.12), lineWidth: 0.5))
            .accessibilityLabel(Text(text))
    }
}

private struct PreviewBubble: View {
    let text: String
    var body: some View {
        Text(text)
            .font(.system(size: 13))
            .foregroundStyle(.primary)
            .frame(maxWidth: 248, alignment: .leading)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color(nsColor: .windowBackgroundColor)))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Color.primary.opacity(0.12), lineWidth: 0.5))
            .accessibilityLabel(Text(text))
    }
}

/// Where a hovered control sits on screen, through an AppKit view that
/// never takes the mouse (so it can't turn the control into a window-drag
/// region or eat its clicks).
@MainActor
final class HintAnchor {
    weak var view: NSView?

    var screenRect: CGRect? {
        guard let view, let window = view.window else { return nil }
        return window.convertToScreen(view.convert(view.bounds, to: nil))
    }
}

private struct HintAnchorProbe: NSViewRepresentable {
    let anchor: HintAnchor
    func makeNSView(context: Context) -> NSView {
        let view = PassthroughView()
        anchor.view = view
        return view
    }
    func updateNSView(_ nsView: NSView, context: Context) { anchor.view = nsView }

    private final class PassthroughView: NSView {
        override func hitTest(_ point: NSPoint) -> NSView? { nil }
        override var mouseDownCanMoveWindow: Bool { false }
    }
}

private struct HoverHintModifier: ViewModifier {
    let text: String
    let hint: HoverHint
    @State private var anchor = HintAnchor()

    func body(content: Content) -> some View {
        content
            .background(HintAnchorProbe(anchor: anchor))
            .onHover { hovering in
                if hovering { hint.schedule(text, for: anchor) } else { hint.cancel(anchor) }
            }
            // A click that changes the text ("Hide Sidebar" → "Show
            // Sidebar") has hidden the hint; the next hover shows the new one.
            .onChange(of: text) { _, _ in hint.cancel(anchor) }
            .onDisappear { hint.cancel(anchor) }
    }
}

extension View {
    /// Rex's tooltip: shown below the view after about 1.5 s of hover. The
    /// same text is the view's accessibility help.
    func rexTooltip(_ text: String) -> some View {
        modifier(HoverHintModifier(text: text, hint: .tooltip))
            .accessibilityHint(Text(text))
    }

    /// Rex's tab-row preview: the full title, right of the row, after about
    /// 2 s of hover.
    func rexPreview(_ text: String) -> some View {
        modifier(HoverHintModifier(text: text, hint: .preview))
    }
}

extension WorkspaceActions {
    /// "Hide Sidebar (⌘/)": a title with the action's live shortcut, as Rex
    /// writes its tooltips.
    func tooltip(_ title: String, action: String) -> String {
        guard let keys = shortcutLabel(action), !keys.isEmpty else { return title }
        return "\(title) (\(keys))"
    }
}
#endif
