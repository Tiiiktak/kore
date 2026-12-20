#if os(macOS)
import AppKit
import SwiftUI

extension View {
    /// Rex's tooltip: a small rounded panel centred below the control,
    /// shown after the pointer rests on it for about 1.5 s, with the title
    /// and the shortcut in a key cap. The text is also the element's
    /// accessibility help (AXHelp), as Rex sets it.
    func paneTooltip(_ title: String, shortcut: String? = nil, help: String? = nil) -> some View {
        modifier(PaneTooltipModifier(title: title, shortcut: shortcut))
            .accessibilityHint(Text(help ?? shortcut.map { "\(title) (\($0))" } ?? title))
    }
}

private struct PaneTooltipModifier: ViewModifier {
    let title: String
    let shortcut: String?
    @State private var anchor = TooltipAnchor.Box()

    func body(content: Content) -> some View {
        content
            .background(TooltipAnchor(box: anchor))
            .onHover { inside in
                if inside {
                    PaneTooltipPanel.shared.schedule(title: title, shortcut: shortcut, anchor: anchor)
                } else {
                    PaneTooltipPanel.shared.cancel(anchor: anchor)
                }
            }
            .onDisappear { PaneTooltipPanel.shared.cancel(anchor: anchor) }
            .simultaneousGesture(TapGesture().onEnded { PaneTooltipPanel.shared.cancel(anchor: anchor) })
    }
}

/// A zero-size AppKit view that tells the tooltip where its control is.
private struct TooltipAnchor: NSViewRepresentable {
    final class Box { weak var view: NSView? }
    let box: Box

    func makeNSView(context: Context) -> NSView {
        let view = PassThroughView()
        box.view = view
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) { box.view = nsView }

    private final class PassThroughView: NSView {
        override func hitTest(_ point: NSPoint) -> NSView? { nil }
        // A plain NSView says it can move the window. The pane header lies in
        // the title bar's band, where that turns every button under a tooltip
        // anchor into a drag region and real clicks never reach it.
        override var mouseDownCanMoveWindow: Bool { false }
    }
}

/// One shared tooltip window, as Rex shows one at a time.
@MainActor
private final class PaneTooltipPanel {
    static let shared = PaneTooltipPanel()
    static let delay: TimeInterval = 1.5

    private var panel: NSPanel?
    private var pending: DispatchWorkItem?
    private weak var owner: TooltipAnchor.Box?

    func schedule(title: String, shortcut: String?, anchor: TooltipAnchor.Box) {
        cancel(anchor: nil)
        owner = anchor
        let work = DispatchWorkItem { [weak self, weak anchor] in
            guard let self, let anchor, self.owner === anchor else { return }
            self.show(title: title, shortcut: shortcut, anchor: anchor)
        }
        pending = work
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.delay, execute: work)
    }

    /// Hides the tooltip; with an anchor, only if that anchor owns it.
    func cancel(anchor: TooltipAnchor.Box?) {
        if let anchor, owner !== anchor { return }
        pending?.cancel()
        pending = nil
        owner = nil
        panel?.orderOut(nil)
    }

    private func show(title: String, shortcut: String?, anchor: TooltipAnchor.Box) {
        guard let view = anchor.view, let window = view.window, window.isVisible else { return }
        let host = NSHostingView(rootView: PaneTooltipContent(title: title, shortcut: shortcut))
        let size = host.fittingSize
        let anchorRect = window.convertToScreen(view.convert(view.bounds, to: nil))
        // Centred under the control, 4 pt below it, kept on screen.
        var origin = CGPoint(x: anchorRect.midX - size.width / 2, y: anchorRect.minY - 4 - size.height)
        if let screen = window.screen?.visibleFrame {
            origin.x = min(max(origin.x, screen.minX + 4), screen.maxX - size.width - 4)
            if origin.y < screen.minY { origin.y = anchorRect.maxY + 4 }
        }
        let panel = self.panel ?? makePanel()
        panel.contentView = host
        panel.setFrame(CGRect(origin: origin, size: size), display: true)
        panel.orderFront(nil)
        self.panel = panel
    }

    private func makePanel() -> NSPanel {
        let panel = NSPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                            backing: .buffered, defer: true)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.ignoresMouseEvents = true
        panel.level = .floating
        panel.isReleasedWhenClosed = false
        panel.hidesOnDeactivate = false
        panel.collectionBehavior = [.transient, .ignoresCycle]
        return panel
    }
}

/// Rex's tooltip body: the title, then the shortcut in a key cap.
private struct PaneTooltipContent: View {
    let title: String
    let shortcut: String?

    var body: some View {
        HStack(spacing: 8) {
            Text(title)
                .font(.system(size: 13))
                .foregroundStyle(.secondary)
                .lineLimit(1)
            if let shortcut {
                Text(shortcut)
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 5)
                    .frame(minHeight: 16)
                    .overlay(RoundedRectangle(cornerRadius: 4, style: .continuous)
                        .strokeBorder(Color.primary.opacity(0.18), lineWidth: 1))
            }
        }
        .padding(.leading, 9)
        .padding(.trailing, shortcut == nil ? 9 : 4)
        .frame(height: 25)
        .frame(maxWidth: 520)
        .background(RoundedRectangle(cornerRadius: 9, style: .continuous).fill(Color(nsColor: .windowBackgroundColor)))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous)
            .strokeBorder(Color.primary.opacity(0.10), lineWidth: 0.5))
        .fixedSize()
    }
}
#endif
