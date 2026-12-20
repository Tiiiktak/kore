#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// One pane: Rex's rounded card with a header (program glyph and one
/// title string, then the Split Right, Split Down, Float, Zoom and Close
/// buttons) over a terminal that fills the rest of the card. Rex has no
/// quick-key row or metadata footer on macOS.
///
/// Measured on Rex 1.0.1 (interaction inventory, Scenario 3): a 36 pt
/// header, the glyph 16x16 at x+11 y+9, the title 18 pt tall at x+31,
/// buttons 22x22 on a 24 pt pitch ending 7 pt from the right edge, a 1 pt
/// hairline that is darker on the focused card, and dimmed header content
/// on unfocused cards.
struct PaneCardView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @ObservedObject private var themes = KoreThemeSelectionStore.shared
    @Environment(\.korePaneDensity) private var density
    @Environment(\.korePaneHeaderVisibility) private var headerVisibility
    @Environment(\.colorScheme) private var scheme
    @Environment(\.korePaneFill) private var fill
    @Environment(\.shellTitlebarReserve) private var titlebarReserve
    let id: String
    var reservesTitlebarLeading: Bool = false
    @State private var hovering = false

    private var isFocused: Bool { model.selectedBlock == id }
    private var block: KorePaneInfo? { model.block(id) }
    private var glass: Bool { fill.terminalIsClear }
    private var radius: CGFloat { fill.cornerRadiusOverride ?? ShellMetrics.cardRadius }
    private var leadingReserve: CGFloat { reservesTitlebarLeading ? titlebarReserve : 0 }

    var body: some View {
        VStack(spacing: 0) {
            if headerVisibility == .always {
                PaneHeaderView(id: id, isFocused: isFocused, hovering: hovering, leadingReserve: leadingReserve)
                    .frame(height: PaneHeaderMetrics.height(density))
                    // `ignoresSafeAreaEdges: []`: keep the header inside the card's
                    // coordinate space so buttons remain clickable in the top titlebar band.
                    .background(PaneTheme.headerFill(scheme, glass: glass).opacity(fill.cardOpacity(scheme)), ignoresSafeAreaEdges: [])
                    .overlay(alignment: .bottom) {
                        PaneHeaderProgressBar(entry: model.livePanes.entry(for: id))
                    }
            } else if leadingReserve > 0 {
                // Keep top lines of terminal output clear of macOS traffic lights & collapsed capsule.
                Color.clear
                    .frame(height: max(0, ShellMetrics.titlebarRowHeight - ShellMetrics.cardInset))
                    .background(PaneTheme.terminalFill(scheme, glass: glass).opacity(fill.cardOpacity(scheme)), ignoresSafeAreaEdges: [])
            }
            panelBody
                .background(PaneTheme.terminalFill(scheme, glass: glass).opacity(fill.cardOpacity(scheme)), ignoresSafeAreaEdges: [])
        }
        .overlay(alignment: .top) {
            if headerVisibility == .onHover, hovering {
                PaneHeaderView(id: id, isFocused: isFocused, hovering: true, floating: true, leadingReserve: 0)
                    .frame(height: density.floatingHeaderHeight)
                    .koreGlassSurface(.regular, in: Capsule())
                    .padding(.leading, leadingReserve > 0 ? leadingReserve + 8 : 8)
                    .padding(.trailing, 8)
                    .padding(.top, 6)
                    .transition(.opacity)
            }
        }
        .clipShape(RoundedRectangle(cornerRadius: radius, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: radius, style: .continuous)
                .strokeBorder(PaneTheme.border(scheme, focused: isFocused), lineWidth: isFocused ? 1.0 : 0.5)
        )
        .onHover { inside in
            hovering = inside
            if inside {
                if shell.hoveredPaneID != id { shell.hoveredPaneID = id }
            } else if shell.hoveredPaneID == id {
                shell.hoveredPaneID = nil
            }
        }
        .onDisappear {
            if shell.hoveredPaneID == id { shell.hoveredPaneID = nil }
        }
        .animation(.easeOut(duration: 0.12), value: hovering)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text(PaneTitle.headerTitle(block, fallback: id)))
    }

    @ViewBuilder private var panelBody: some View {
        switch block?.panelKind ?? .terminal {
        case .terminal:
            terminal
        case .file:
            RemoteFilesView(
                initialPath: block?.panelFilePath ?? "~",
                embeddedInPane: true,
                onOpenTerminalAtPath: { path in
                    Task {
                        _ = await model.splitBlock(
                            id,
                            direction: .horizontal,
                            side: .after,
                            flavor: .terminal,
                            panelConfig: ["cwd": .string(path)]
                        )
                    }
                },
                onPathChanged: { newPath in
                    Task { await model.updateBlockConfig(id, config: ["path": .string(newPath)]) }
                }
            )
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .simultaneousGesture(TapGesture().onEnded {
                model.select(block: id)
                if let found = model.floatingLayer(containing: id) {
                    Task { await model.raiseLayer(session: found.sessionID, layer: found.layer.layerID) }
                }
            })
        case .browser:
            EmbeddedBrowserView(
                initialURL: block?.panelBrowserURL ?? "",
                embeddedInPane: true,
                onURLChanged: { newURL in
                    Task { await model.updateBlockConfig(id, config: ["url": .string(newURL)]) }
                }
            )
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .simultaneousGesture(TapGesture().onEnded {
                model.select(block: id)
                if let found = model.floatingLayer(containing: id) {
                    Task { await model.raiseLayer(session: found.sessionID, layer: found.layer.layerID) }
                }
            })
        case .custom(let customFlavor):
            VStack(spacing: 8) {
                Image(systemName: "puzzlepiece.extension")
                    .font(.system(size: 26, weight: .light))
                    .foregroundStyle(.secondary)
                Text(customFlavor)
                    .font(.system(size: 13, weight: .medium, design: .monospaced))
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    @ViewBuilder private var terminal: some View {
        Group {
            if KoreTerminalStreamController.usesEngine {
                TerminalMetalPaneView(id: id)
            } else {
                TerminalViewportView(
                    pane: model.terminalPane(for: id),
                    isActive: isFocused,
                    onInput: { bytes in model.sendTerminalInput(blockID: id, bytes: bytes) },
                    onResize: { cols, rows in model.reportTerminalSize(blockID: id, cols: cols, rows: rows) },
                    onLoadScrollback: { model.loadScrollback(blockID: id) }
                )
            }
        }
        .padding(.horizontal, density.terminalPaddingH)
        .padding(.vertical, density.terminalPaddingV)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .overlay {
            if !model.isBlockReachable(id) {
                VStack(spacing: 10) {
                    Image(systemName: "wifi.exclamationmark")
                        .font(.system(size: 28, weight: .light))
                        .foregroundStyle(.orange)
                    Text(model.remoteHostBadge(for: id).map { ShellL10n.tr("pane.unreachable.host", $0) } ?? ShellL10n.tr("pane.unreachable.default"))
                        .font(.headline)
                    Text(ShellL10n.tr("pane.unreachable.desc"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Button(ShellL10n.tr("pane.unreachable.retry")) {
                        Task { await model.refresh() }
                    }
                    .controlSize(.small)
                    .koreGlassButton()
                }
                .padding(20)
                .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            }
        }
        .simultaneousGesture(TapGesture().onEnded {
            model.select(block: id)
            if let found = model.floatingLayer(containing: id) {
                Task { await model.raiseLayer(session: found.sessionID, layer: found.layer.layerID) }
            }
        })
    }
}

/// Header geometry. Comfortable is Rex's measured 36 pt row; Compact keeps
/// KoreDesign's compact height.
enum PaneHeaderMetrics {
    static func height(_ density: KorePaneDensity) -> CGFloat { density == .comfortable ? 34 : density.paneHeaderHeight }
    static let contentLift: CGFloat = 1
    static let glyphLeading: CGFloat = 11
    static let titleGap: CGFloat = 5
    static let buttonTrailing: CGFloat = 7
    static let buttonSize: CGFloat = 22
    static let buttonSpacing: CGFloat = 3
    static let handleHeight: CGFloat = 26
}

/// Thin 2px OSC 9;4 accent progress bar along the bottom edge of a pane header.
/// Observes only its own `PaneLiveEntry` (`@Observable`) so keystrokes never fan out to `PaneCardView`.
private struct PaneHeaderProgressBar: View {
    let entry: PaneLiveEntry

    var body: some View {
        let progress = entry.progress
        let state = progress.state
        if state != .remove {
            let tint: Color = state == .error ? .red : (state == .pause ? .orange : .accentColor)
            GeometryReader { proxy in
                ZStack(alignment: .leading) {
                    Rectangle().fill(tint.opacity(0.18))
                    if state == .indeterminate {
                        Rectangle()
                            .fill(tint)
                            .frame(width: proxy.size.width * 0.35)
                    } else {
                        let fraction = min(max(Double(progress.progress) / 100.0, 0), 1)
                        Rectangle()
                            .fill(tint)
                            .frame(width: proxy.size.width * fraction)
                    }
                }
            }
            .frame(height: 2)
            .allowsHitTesting(false)
        }
    }
}

/// The frosted Liquid Glass header row: Agent/Program glyph, title, remote host badge,
/// live status dot, window drag stretch, and Liquid Glass action buttons.
struct PaneHeaderView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String
    let isFocused: Bool
    var hovering = false
    var floating = false
    var leadingReserve: CGFloat = 0
    @State private var headerWidth: CGFloat = 600

    private var statusDotColor: Color? {
        guard let state = ActivityState(block: model.block(id)) else { return nil }
        switch state {
        case .blocked: return .orange
        case .error: return .red
        case .working: return ShellColors.workingAccent
        case .done: return .green
        case .idle: return nil
        }
    }

    var body: some View {
        let showButtons = isFocused || hovering
        let effectiveReserve = floating ? 0 : leadingReserve
        let availableAfterReserve = max(0, headerWidth - effectiveReserve)
        let compactButtons = availableAfterReserve < 210
        HStack(spacing: 0) {
            if effectiveReserve > 0 {
                Color.clear.frame(width: effectiveReserve, height: 1)
            }
            PaneMoveHandle(id: id)
                .frame(minWidth: 0)
                .layoutPriority(1)
            if let dotColor = statusDotColor {
                Circle()
                    .fill(dotColor)
                    .frame(width: 6, height: 6)
                    .padding(.leading, 4)
            }
            if !compactButtons, let badge = model.remoteHostBadge(for: id) {
                HStack(spacing: 3) {
                    Image(systemName: "globe")
                        .font(.system(size: 9, weight: .semibold))
                    Text(badge)
                        .font(.system(size: 10, weight: .medium))
                        .lineLimit(1)
                }
                .foregroundStyle(.secondary)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Color.primary.opacity(0.06), in: Capsule())
                .padding(.leading, 6)
                .layoutPriority(0.5)
            }
            PaneHeaderDragArea(blockID: id)
                .frame(minWidth: 0, maxWidth: .infinity, maxHeight: .infinity)
            if showButtons {
                PaneHeaderButtons(id: id, compact: compactButtons)
                    .fixedSize()
                    .layoutPriority(2)
                    .padding(.trailing, PaneHeaderMetrics.buttonTrailing)
                    .transition(.opacity)
            }
        }
        .padding(.leading, PaneHeaderMetrics.glyphLeading - 5)
        .frame(minWidth: 0, maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
        .padding(.bottom, floating ? 0 : PaneHeaderMetrics.contentLift)
        .opacity(isFocused ? 1 : 0.62)
        .animation(.easeOut(duration: 0.12), value: showButtons)
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { w in
            if w > 0 { headerWidth = w }
        }
        .clipped()
        .contentShape(Rectangle())
        .contextMenu { PaneHeaderMenu(id: id) }
    }
}

/// Rex's Move handle: hovering turns the glyph into the 4-arrow move icon
/// and puts a grey capsule behind glyph and title; the tooltip shows the
/// full title. Dragging moves the pane next to the pane it's dropped on
/// (`WorkspaceModel.moveBlock`), and a double click renames the pane.
struct PaneMoveHandle: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.paneMoveDrop) private var drop
    @Environment(\.floatingLayerDrag) private var floatingDrag
    let id: String
    @State private var hovering = false
    @State private var dragging = false

    var body: some View {
        let block = model.block(id)
        let isFloating = block?.layerKind == .floating
        let title = PaneTitle.headerTitle(block, fallback: id)
        let parts = PaneTitle.splitTitleAndCwd(block, fallback: id)
        HStack(spacing: PaneHeaderMetrics.titleGap) {
            if hovering || dragging {
                Image(systemName: "arrow.up.and.down.and.arrow.left.and.right")
                    .font(.system(size: 11, weight: .regular))
                    .foregroundStyle(.secondary)
                    .frame(width: 16, height: 16)
            } else {
                KoreAgentBrandIcon(block: block, size: 14)
                    .frame(width: 16, height: 16)
            }
            HStack(spacing: 5) {
                Text(parts.primary)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(.primary)
                    .lineLimit(1)
                    .layoutPriority(1)
                if let cwd = parts.secondary {
                    Text(cwd)
                        .font(.system(size: 12))
                        .foregroundStyle(.tertiary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .layoutPriority(0)
                }
            }
            .frame(height: 18)
        }
        .padding(.leading, 5)
        .padding(.trailing, 7)
        .frame(height: PaneHeaderMetrics.handleHeight)
        .background(Capsule().fill(Color.primary.opacity(hovering || dragging ? 0.07 : 0)))
        .contentShape(Capsule())
        .onHover { hovering = $0 }
        .paneHeaderInfoTooltip(
            title: title,
            status: ActivityState(block: block)?.localizedTitle ?? ShellL10n.tr("activity.idle"),
            cwd: PaneTitle.cwd(block)
        )
        // The handle sits in the title bar's band, where SwiftUI's hosting
        // view answers `mouseDownCanMoveWindow` with `true`: a SwiftUI
        // DragGesture here moved the window, not the pane. Rex backs its
        // title capsule with an AppKit view that answers `false`
        // (`PaneHeaderTitleCapsuleView`), and so does Kore.
        .overlay {
            GeometryReader { proxy in
                PaneMoveDragArea(blockID: id,
                                 isFloating: isFloating,
                                 origin: proxy.frame(in: .named(PaneMoveDrop.space)).origin,
                                 dragging: $dragging, drop: drop, floatingDrag: floatingDrag)
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(ShellL10n.tr("pane.move.a11y", title)))
        .accessibilityAddTraits(.isButton)
        .accessibilityAction { model.select(block: id) }
        .accessibilityAction(named: Text(ShellL10n.tr("pane.rename.a11y"))) { PaneCommand.rename.perform(on: id, in: model) }
    }
}

/// The Move handle's mouse handling. A drag of 4 pt or more moves the
/// pane next to the pane it's dropped on, a click selects it, a double
/// click renames it, and a right click opens the header menu.
struct PaneMoveDragArea: NSViewRepresentable {
    let blockID: String
    let isFloating: Bool
    /// The handle's origin in `PaneMoveDrop.space`.
    let origin: CGPoint
    @Binding var dragging: Bool
    let drop: PaneMoveDrop
    let floatingDrag: FloatingLayerDrag

    func makeNSView(context: Context) -> HandleView { update(HandleView()) }
    func updateNSView(_ view: HandleView, context: Context) { _ = update(view) }

    private func update(_ view: HandleView) -> HandleView {
        view.blockID = blockID
        view.isFloating = isFloating
        view.origin = origin
        view.drop = drop
        view.floatingDrag = floatingDrag
        view.setDragging = { dragging = $0 }
        return view
    }

    final class HandleView: NSView {
        var blockID = ""
        var isFloating = false
        var origin = CGPoint.zero
        var drop = PaneMoveDrop()
        var floatingDrag = FloatingLayerDrag()
        var setDragging: (Bool) -> Void = { _ in }
        private var downPoint: CGPoint?
        private var downWindowPoint: NSPoint?
        private var dragging = false

        override var isFlipped: Bool { true }
        override var mouseDownCanMoveWindow: Bool { false }
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

        // The title bar's drag region doesn't consult this view, so a drag
        // that starts here still moved the window. Like Rex's
        // `PaneTopWindowDragGuard`, turn window moving off while the
        // pointer is over the handle, before any mouse-down arrives.
        private var lockedWindow: NSWindow?
        private var hoverArea: NSTrackingArea?

        override func updateTrackingAreas() {
            super.updateTrackingAreas()
            if let hoverArea { removeTrackingArea(hoverArea) }
            let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                                      owner: self, userInfo: nil)
            addTrackingArea(area)
            hoverArea = area
        }

        private func lock() {
            guard lockedWindow == nil, let window, window.isMovable else { return }
            window.isMovable = false
            lockedWindow = window
        }

        private func unlock() {
            lockedWindow?.isMovable = true
            lockedWindow = nil
        }

        override func mouseEntered(with event: NSEvent) { lock() }
        override func mouseExited(with event: NSEvent) { if downPoint == nil { unlock() } }
        override func viewWillMove(toWindow newWindow: NSWindow?) {
            if newWindow !== window { unlock() }
            super.viewWillMove(toWindow: newWindow)
        }

        private func spacePoint(_ event: NSEvent) -> CGPoint {
            let local = convert(event.locationInWindow, from: nil)
            return CGPoint(x: origin.x + local.x, y: origin.y + local.y)
        }

        override func mouseDown(with event: NSEvent) {
            downPoint = convert(event.locationInWindow, from: nil)
            downWindowPoint = event.locationInWindow
            dragging = false
            lock()
            guard let model = WorkspaceActions.shared.model else { return }
            if event.clickCount == 2 {
                PaneCommand.rename.perform(on: blockID, in: model)
            } else {
                model.select(block: blockID)
                if isFloating, let found = model.floatingLayer(containing: blockID) {
                    Task { await model.raiseLayer(session: found.sessionID, layer: found.layer.layerID) }
                }
            }
        }

        override func mouseDragged(with event: NSEvent) {
            guard let start = downPoint, let winStart = downWindowPoint else { return }
            let now = convert(event.locationInWindow, from: nil)
            if !dragging, hypot(now.x - start.x, now.y - start.y) < 4 { return }
            if !dragging { dragging = true; setDragging(true) }
            if isFloating {
                // Window Y grows upward; layout Y grows downward.
                let delta = CGSize(width: event.locationInWindow.x - winStart.x,
                                   height: winStart.y - event.locationInWindow.y)
                floatingDrag.changed(blockID, delta)
            } else {
                drop.changed(blockID, spacePoint(event))
            }
        }

        override func mouseUp(with event: NSEvent) {
            defer {
                downPoint = nil
                downWindowPoint = nil
                dragging = false
                let inside = bounds.contains(convert(event.locationInWindow, from: nil))
                if !inside { unlock() }
            }
            guard dragging else { return }
            setDragging(false)
            if isFloating, let winStart = downWindowPoint {
                let delta = CGSize(width: event.locationInWindow.x - winStart.x,
                                   height: winStart.y - event.locationInWindow.y)
                floatingDrag.ended(blockID, delta)
            } else {
                drop.ended(blockID, spacePoint(event))
            }
        }

        override func menu(for event: NSEvent) -> NSMenu? {
            PaneMenus.make(PaneCommand.headerMenu, blockID: blockID, hasSelection: false)
        }
    }
}

/// Where a dragged Move handle can land; `WindowLayoutView` provides it.
struct PaneMoveDrop {
    static let space = "window"
    var changed: (String, CGPoint) -> Void = { _, _ in }
    var ended: (String, CGPoint) -> Void = { _, _ in }
}

/// Interactive drag-move for floating pane headers; `WindowLayoutView` provides it.
struct FloatingLayerDrag {
    var changed: (String, CGSize) -> Void = { _, _ in }
    var ended: (String, CGSize) -> Void = { _, _ in }
}

extension EnvironmentValues {
    @Entry var paneMoveDrop = PaneMoveDrop()
    @Entry var floatingLayerDrag = FloatingLayerDrag()
}

/// The header's empty stretch: drags the window for tiled panes, or moves the
/// floating layer when the pane is floating, and opens the header menu on a
/// right click.
struct PaneHeaderDragArea: NSViewRepresentable {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.floatingLayerDrag) private var floatingDrag
    let blockID: String

    func makeNSView(context: Context) -> DragView {
        let view = DragView()
        update(view)
        return view
    }

    func updateNSView(_ view: DragView, context: Context) { update(view) }

    private func update(_ view: DragView) {
        view.blockID = blockID
        view.isFloating = model.block(blockID)?.layerKind == .floating
        view.floatingDrag = floatingDrag
    }

    final class DragView: NSView {
        var blockID = ""
        var isFloating = false
        var floatingDrag = FloatingLayerDrag()
        private var dragStart: NSPoint?
        // `false`, and the drag is started by hand in `mouseDown`. A view in
        // the title bar's band that answers `true` makes AppKit treat the
        // band around it as a drag region, buttons included, so real clicks
        // on the header buttons moved the window instead of pressing them.
        override var mouseDownCanMoveWindow: Bool { false }
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        override func mouseDown(with event: NSEvent) {
            if let model = WorkspaceActions.shared.model {
                model.select(block: blockID)
                if isFloating, let found = model.floatingLayer(containing: blockID) {
                    Task { await model.raiseLayer(session: found.sessionID, layer: found.layer.layerID) }
                }
            }
            if isFloating {
                dragStart = event.locationInWindow
            } else if event.clickCount == 2 {
                window?.performZoom(nil)
            } else {
                window?.performDrag(with: event)
            }
        }
        override func mouseDragged(with event: NSEvent) {
            guard isFloating, let start = dragStart else { return }
            let delta = CGSize(width: event.locationInWindow.x - start.x,
                               height: start.y - event.locationInWindow.y)
            floatingDrag.changed(blockID, delta)
        }
        override func mouseUp(with event: NSEvent) {
            guard isFloating, let start = dragStart else { return }
            dragStart = nil
            let delta = CGSize(width: event.locationInWindow.x - start.x,
                               height: start.y - event.locationInWindow.y)
            if hypot(delta.width, delta.height) >= 2 {
                floatingDrag.ended(blockID, delta)
            }
        }
        override func menu(for event: NSEvent) -> NSMenu? {
            PaneMenus.make(PaneCommand.headerMenu, blockID: blockID, hasSelection: false)
        }
    }
}

/// Keys for Customize View > Pane Buttons.
enum PaneButtonVisibility {
    static let splitRightKey = "kore.pane.buttons.splitRight"
    static let splitDownKey = "kore.pane.buttons.splitDown"
    static let floatKey = "kore.pane.buttons.float"
    static let zoomKey = "kore.pane.buttons.zoom"
    static let minimizeKey = "kore.pane.buttons.minimize"
    static let closeKey = "kore.pane.buttons.close"
}

/// Rex's pane header actions, left to right: Split Right, Split Down,
/// Float/Dock, Minimize (when floating), Zoom, Close. With one pane in the tab
/// Float (when tiled), Zoom and Close are disabled; a floating pane's Float
/// button switches to Dock Pane (always enabled); a zoomed pane shows only
/// Restore Pane (selected) and Close.
struct PaneHeaderButtons: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @AppStorage(PaneButtonVisibility.splitRightKey) private var showSplitRight = true
    @AppStorage(PaneButtonVisibility.splitDownKey) private var showSplitDown = true
    @AppStorage(PaneButtonVisibility.floatKey) private var showFloat = true
    @AppStorage(PaneButtonVisibility.zoomKey) private var showZoom = true
    @AppStorage(PaneButtonVisibility.minimizeKey) private var showMinimize = true
    @AppStorage(PaneButtonVisibility.closeKey) private var showClose = true
    let id: String
    var compact: Bool = false

    var body: some View {
        let zoomed = model.effectiveZoomedBlock == id
        let floating = model.block(id)?.layerKind == .floating
        let findOpen = shell.findBarBlockID == id
        HStack(spacing: PaneHeaderMetrics.buttonSpacing) {
            if !zoomed {
                if !compact && showSplitRight { button(.splitRight, "rectangle.split.2x1") }
                if !compact && showSplitDown { button(.splitDown, "rectangle.split.1x2") }
                if !compact && showFloat {
                    button(.float, floating ? "rectangle.inset.filled" : "macwindow.on.rectangle",
                           floating: floating, selected: floating)
                }
                if !compact && floating && showMinimize {
                    PaneHeaderButton(
                        command: .float,
                        symbol: "minus",
                        title: ShellL10n.tr("pane.minimize_floating"),
                        shortcut: WorkspaceActions.shared.shortcutLabel("pane.minimize_floating"),
                        selected: false,
                        enabled: model.connected
                    ) {
                        model.select(block: id)
                        WorkspaceActions.shared.perform("pane.minimize_floating")
                    }
                }
                if showZoom { button(.zoom, "arrow.up.left.and.arrow.down.right") }
            } else {
                button(.zoom, "arrow.down.right.and.arrow.up.left", zoomed: true, selected: true)
            }
            if findOpen {
                PaneHeaderButton(
                    command: .resetTerminal,
                    symbol: "magnifyingglass",
                    title: ShellL10n.tr("pane.find.close"),
                    shortcut: "⌘F",
                    selected: true,
                    enabled: model.connected
                ) {
                    shell.closeFind()
                }
            }
            if showClose { button(.close, "xmark") }
        }
    }

    private func button(_ command: PaneCommand, _ symbol: String, zoomed: Bool = false,
                        floating: Bool = false, selected: Bool = false) -> some View {
        PaneHeaderButton(command: command, symbol: symbol, title: command.title(zoomed: zoomed, floating: floating),
                         shortcut: command.shortcutLabel, selected: selected,
                         enabled: command.isEnabled(for: id, in: model)) {
            command.perform(on: id, in: model)
        }
    }
}

private struct PaneHeaderButton: View {
    let command: PaneCommand
    let symbol: String
    let title: String
    let shortcut: String?
    let selected: Bool
    let enabled: Bool
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 12, weight: selected ? .semibold : .regular))
                .frame(width: PaneHeaderMetrics.buttonSize, height: PaneHeaderMetrics.buttonSize)
                .background(Circle().fill(selected ? Color.accentColor.opacity(0.20)
                    : Color.primary.opacity(hovering && enabled ? 0.09 : 0)))
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(selected ? Color.accentColor : (hovering && enabled ? Color.primary : Color.secondary))
        .opacity(enabled ? 1 : 0.38)
        .disabled(!enabled)
        .onHover { hovering = $0 }
        .paneTooltip(title, shortcut: shortcut)
        .accessibilityLabel(Text(title))
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// What a pane shows as its title, cwd and glyph.
enum PaneTitle {
    /// The program's title (OSC 0/2) when it set one, else the block's label.
    static func title(_ block: KorePaneInfo?, fallback: String) -> String {
        guard let block else { return fallback }
        if block.isCustomLabel { return block.label }
        if !block.title.isEmpty { return block.title }
        return block.label.isEmpty ? fallback : block.label
    }

    /// The header's one string, as Rex shows it: "zsh ~/path", or the
    /// custom label alone when the pane was renamed.
    static func headerTitle(_ block: KorePaneInfo?, fallback: String) -> String {
        let parts = splitTitleAndCwd(block, fallback: fallback)
        if let secondary = parts.secondary { return "\(parts.primary) \(secondary)" }
        return parts.primary
    }

    /// Rex's two-tone inline typography split: program title in `.primary` + `~/cwd` in quiet `.tertiary`.
    static func splitTitleAndCwd(_ block: KorePaneInfo?, fallback: String) -> (primary: String, secondary: String?) {
        if let block, block.isCustomLabel { return (block.label, nil) }
        let rawTitle = title(block, fallback: fallback)
        guard let cwd = cwd(block), !cwd.isEmpty else { return (rawTitle, nil) }
        if rawTitle == cwd { return (rawTitle, nil) }
        if rawTitle.hasSuffix(" \(cwd)") {
            let prefix = String(rawTitle.dropLast(cwd.count + 1)).trimmingCharacters(in: .whitespaces)
            if !prefix.isEmpty { return (prefix, cwd) }
        }
        if rawTitle.contains(cwd) { return (rawTitle, nil) }
        return (rawTitle, cwd)
    }

    /// The cwd (OSC 7) with a home directory shortened to `~`, as Rex shows it.
    static func cwd(_ block: KorePaneInfo?) -> String? {
        guard var cwd = block?.cwd, !cwd.isEmpty else { return nil }
        if let url = URL(string: cwd), url.scheme == "file" { cwd = url.path }
        return abbreviate(cwd)
    }

    static func abbreviate(_ path: String) -> String {
        if path == "/root" || path.hasPrefix("/root/") { return "~" + path.dropFirst(5) }
        for prefix in ["/home/", "/Users/"] where path.hasPrefix(prefix) {
            let rest = path.dropFirst(prefix.count)
            guard let slash = rest.firstIndex(of: "/") else { return "~" }
            return "~" + rest[slash...]
        }
        return path
    }

    /// SF Symbols stand in for Rex's program glyph set.
    static func glyph(_ block: KorePaneInfo?) -> String {
        // The program is the title's first word ("zsh ~", "vim notes.md").
        let program = (block?.title.split(separator: " ").first.map(String.init) ?? "").lowercased()
        switch program {
        case let p where ["claude", "codex", "agy", "gemini", "opencode", "cursor", "pi"].contains(where: p.contains):
            return "sparkles"
        case let p where ["vim", "nvim", "nano", "emacs", "hx"].contains(p): return "pencil"
        case let p where ["ssh", "mosh"].contains(p): return "network"
        case let p where ["python", "python3", "node", "ruby", "irb"].contains(p): return "chevron.left.forwardslash.chevron.right"
        case let p where ["top", "htop", "btop"].contains(p): return "gauge.with.dots.needle.33percent"
        default: return "apple.terminal"
        }
    }
}
#endif
