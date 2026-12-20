#if os(macOS)
import AppKit
import SwiftUI

extension View {
    /// Rex's tooltip: a small rounded panel centred below the control,
    /// shown after a brief hover delay, with the title and optional shortcut key cap.
    func paneTooltip(_ title: String, shortcut: String? = nil, help: String? = nil) -> some View {
        modifier(PaneTooltipModifier(kind: .compact(title: title, shortcut: shortcut)))
            .accessibilityHint(Text(help ?? shortcut.map { "\(title) (\($0))" } ?? title))
    }

    /// Rex's rich pane-header hover card (two-row frosted card: `title + status`
    /// on row 1 and `cwd` on row 2, aligned beneath the pane title pill).
    func paneHeaderInfoTooltip(title: String, status: String?, cwd: String?) -> some View {
        modifier(PaneTooltipModifier(kind: .paneInfo(title: title, status: status, cwd: cwd)))
            .accessibilityHint(Text([title, status, cwd].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")))
    }
}

private enum PaneTooltipKind: Equatable {
    case compact(title: String, shortcut: String?)
    case paneInfo(title: String, status: String?, cwd: String?)

    var delay: TimeInterval {
        switch self {
        case .compact: return 0.45
        case .paneInfo: return 0.28
        }
    }
}

private struct PaneTooltipModifier: ViewModifier {
    let kind: PaneTooltipKind
    @State private var anchor = TooltipAnchor.Box()

    func body(content: Content) -> some View {
        content
            .background(TooltipAnchor(box: anchor))
            .onHover { inside in
                if inside {
                    PaneTooltipPanel.shared.schedule(kind: kind, anchor: anchor)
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
        override var mouseDownCanMoveWindow: Bool { false }
    }
}

/// One shared tooltip window, matching Rex's single-active floating popover feel.
@MainActor
private final class PaneTooltipPanel {
    static let shared = PaneTooltipPanel()

    private var panel: NSPanel?
    private var pending: DispatchWorkItem?
    private weak var owner: TooltipAnchor.Box?

    func schedule(kind: PaneTooltipKind, anchor: TooltipAnchor.Box) {
        cancel(anchor: nil)
        owner = anchor
        let work = DispatchWorkItem { [weak self, weak anchor] in
            guard let self, let anchor, self.owner === anchor else { return }
            self.show(kind: kind, anchor: anchor)
        }
        pending = work
        DispatchQueue.main.asyncAfter(deadline: .now() + kind.delay, execute: work)
    }

    /// Hides the tooltip; with an anchor, only if that anchor owns it.
    func cancel(anchor: TooltipAnchor.Box?) {
        if let anchor, owner !== anchor { return }
        pending?.cancel()
        pending = nil
        owner = nil
        panel?.orderOut(nil)
    }

    private func show(kind: PaneTooltipKind, anchor: TooltipAnchor.Box) {
        guard let view = anchor.view, let window = view.window, window.isVisible else { return }
        let rootView: AnyView = switch kind {
        case .compact(let title, let shortcut):
            AnyView(PaneTooltipContent(title: title, shortcut: shortcut))
        case .paneInfo(let title, let status, let cwd):
            AnyView(PaneHeaderInfoTooltipContent(title: title, status: status, cwd: cwd))
        }
        let host = NSHostingView(rootView: rootView)
        let size = host.fittingSize
        let anchorRect = window.convertToScreen(view.convert(view.bounds, to: nil))

        var origin: CGPoint
        switch kind {
        case .compact:
            origin = CGPoint(x: anchorRect.midX - size.width / 2, y: anchorRect.minY - 5 - size.height)
        case .paneInfo:
            // Leading-aligned directly below the pane title capsule (matching Rex).
            origin = CGPoint(x: anchorRect.minX, y: anchorRect.minY - 6 - size.height)
        }
        if let screen = window.screen?.visibleFrame {
            origin.x = min(max(origin.x, screen.minX + 6), screen.maxX - size.width - 6)
            if origin.y < screen.minY + 4 { origin.y = anchorRect.maxY + 6 }
        }

        let panel = self.panel ?? makePanel()
        panel.contentView = host
        panel.setFrame(CGRect(origin: origin, size: size), display: true)
        panel.alphaValue = 0
        panel.orderFront(nil)
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.12
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            panel.animator().alphaValue = 1
        }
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

/// Rex's compact control tooltip: title + optional shortcut key cap.
private struct PaneTooltipContent: View {
    let title: String
    let shortcut: String?

    var body: some View {
        HStack(spacing: 8) {
            Text(title)
                .font(.system(size: 12.5))
                .foregroundStyle(.primary)
                .lineLimit(1)
            if let shortcut {
                Text(shortcut)
                    .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 5)
                    .frame(minHeight: 16)
                    .overlay(RoundedRectangle(cornerRadius: 4, style: .continuous)
                        .strokeBorder(Color.primary.opacity(0.18), lineWidth: 1))
            }
        }
        .padding(.leading, 9)
        .padding(.trailing, shortcut == nil ? 9 : 5)
        .frame(height: 26)
        .frame(maxWidth: 420)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous)
            .strokeBorder(Color.primary.opacity(0.12), lineWidth: 0.5))
        .fixedSize()
    }
}

/// Rex's frosted floating pane info tooltip (`title + status` on row 1, `cwd` on row 2).
private struct PaneHeaderInfoTooltipContent: View {
    let title: String
    let status: String?
    let cwd: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 14) {
                Text(title)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(.primary)
                    .lineLimit(1)
                if let status, !status.isEmpty {
                    Text(status)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            if let cwd, !cwd.isEmpty {
                Text(cwd)
                    .font(.system(size: 11.5, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .frame(maxWidth: 460, alignment: .leading)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous)
            .strokeBorder(Color.primary.opacity(0.12), lineWidth: 0.5))
        .fixedSize()
    }
}
#endif
