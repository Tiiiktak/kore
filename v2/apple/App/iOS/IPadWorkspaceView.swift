#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// iPadOS split workspace matching rex-ios-ui-spec §2.4 / S6 & S8:
/// - Collapsible `284pt` sidebar reusing `IOSSessionsListView(style: .ipadSidebar)`.
/// - Multi-pane split detail driven directly by `KoreWindowLayout` (`Sources/KoreProtocol/LayoutGeometry.swift`).
/// - Rounded `18pt` pane cards over `6pt` gutters, draggable split dividers, per-pane top-right `...` menu.
/// - Floating top-left `KoreGlassContainer` header bar whose measured frame reserves top clearance
///   on every intersecting pane so neighbouring panes are never covered.
struct IPadWorkspaceView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @ObservedObject private var unreadTracker = IOSUnreadTracker.shared
    @Environment(\.colorScheme) private var colorScheme

    let onOpenSettings: () -> Void
    let onOpenConnect: () -> Void

    @Namespace private var headerNS
    @State private var headerSize = CGSize(width: 360, height: 36)
    @State private var detailWidth: CGFloat = 700

    private var gutterColor: Color {
        colorScheme == .dark ? Color.black : Color(koreHex: 0xEBEBF0)
    }

    private var focusedBlockID: String? {
        model.selectedBlock ?? model.blocks.first?.id
    }

    private var focusedBlock: KoreBlock? {
        focusedBlockID.flatMap(model.block(_:))
    }

    private var hasActiveTerminal: Bool {
        model.connected && focusedBlockID != nil
    }

    /// Occupied rect of the floating header in `detailWorkspace`'s inner coordinate space.
    private var headerOcclusionRect: CGRect {
        CGRect(
            x: 12,
            y: 0,
            width: max(headerSize.width, 140) + 12,
            height: 12 + max(headerSize.height, 36) + 8
        )
    }

    var body: some View {
        HStack(spacing: 0) {
            if shell.sidebarVisible {
                IOSSessionsListView(
                    style: .ipadSidebar,
                    onSelectBlock: { id in
                        selectPane(id)
                    },
                    onOpenSettings: onOpenSettings,
                    onOpenConnect: onOpenConnect
                )
                .frame(width: 284)
                .transition(.move(edge: .leading))

                Rectangle()
                    .fill(gutterColor)
                    .frame(width: 6)
                    .ignoresSafeArea()
            }

            detailWorkspace
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(gutterColor.ignoresSafeArea())
        .animation(.spring(response: 0.28, dampingFraction: 0.88), value: shell.sidebarVisible)
        .onAppear {
            if let block = focusedBlock {
                shell.activeBlockID = block.id
                unreadTracker.markViewed(block: block)
            }
        }
        .onChange(of: model.selectedBlock) { _, newID in
            if let newID {
                shell.activeBlockID = newID
                if let block = model.block(newID) {
                    unreadTracker.markViewed(block: block)
                }
            }
        }
    }

    private func selectPane(_ id: String) {
        if let sid = model.block(id)?.sessionID, sid != model.selectedSession {
            model.select(session: sid)
        }
        model.select(block: id)
        shell.activeBlockID = id
        if let block = model.block(id) {
            unreadTracker.markViewed(block: block)
        }
        IOSTerminalFocusCoordinator.shared.requestFocusOnActivePane(in: shell.window)
    }

    // MARK: - Detail Multi-Pane Workspace

    @ViewBuilder
    private var detailWorkspace: some View {
        ZStack(alignment: .topLeading) {
            if !model.connected {
                disconnectedDetail
            } else if let window = model.objectModel?.view.windows.first, !window.blockIDs.isEmpty {
                IPadWindowLayoutView(
                    window: window,
                    gutterColor: gutterColor,
                    headerOcclusionRect: headerOcclusionRect,
                    onSelectPane: { selectPane($0) }
                )
            } else if let id = focusedBlockID {
                IPadPaneCardView(
                    id: id,
                    headerClearance: headerOcclusionRect.maxY,
                    menuTopInset: 10,
                    onSelectPane: { selectPane($0) }
                )
            } else {
                emptyDetail
            }

            floatingDetailHeaderBar
                .onGeometryChange(for: CGSize.self) { proxy in
                    proxy.size
                } action: { newSize in
                    if newSize.width > 0 && newSize.height > 0 {
                        headerSize = newSize
                    }
                }
                .padding(.top, 12)
                .padding(.leading, 12)

            VStack(spacing: 6) {
                IOSConnectionStatusBanner()
            }
            .padding(.top, headerOcclusionRect.maxY + 4)
            .padding(.horizontal, 16)
            .frame(maxWidth: 460)
            .frame(maxWidth: .infinity, alignment: .trailing)
        }
        .onGeometryChange(for: CGFloat.self) { proxy in
            proxy.size.width
        } action: { newWidth in
            if newWidth > 0 { detailWidth = newWidth }
        }
        .padding(6)
        .koreSafeAreaBar(edge: .bottom) {
            if shell.composerExpanded, let activeID = focusedBlockID, model.connected {
                IOSComposerBar(
                    onSubmitPaste: { payload in
                        shell.submitComposerPaste(payload, blockID: activeID, model: model)
                    },
                    onClose: {
                        withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                            shell.composerExpanded = false
                        }
                        IOSTerminalFocusCoordinator.shared.restoreFocusToActivePane(in: shell.window)
                    }
                )
                .padding(.bottom, 6)
            }
        }
    }

    // MARK: - Floating Detail Header Bar + Liquid Glass Title Pill (Spec §1.3 & §2.4 / S6, S8)

    private var floatingDetailHeaderBar: some View {
        let id = focusedBlockID ?? ""
        let block = focusedBlock
        let title = IOSBlockPresentation.displayTitle(block, fallback: model.connected ? "Terminal" : "Kore")
        let cwd = IOSBlockPresentation.abbreviatedCwd(block)
        let kind = IOSProgramKind(block: block)
        let state = IOSActivityState(block: block, pane: model.terminalPanes[id])
        let hasUnread = unreadTracker.hasUnreadAttention(block: block, pane: model.terminalPanes[id])
        let paneCount = model.objectModel?.view.windows.first?.blockIDs.count ?? max(1, model.blocks.count)
        let sessionSubtitle = (block?.sessionID ?? model.selectedSession)
            .map(IOSBlockPresentation.sessionDisplayName)
            ?? IOSBlockPresentation.hostDisplayName(model.host)
        let usesDarkChrome = hasActiveTerminal || colorScheme == .dark
        let primaryForeground: Color = usesDarkChrome ? .white : Color(koreHex: KorePalette.textPrimaryLight)
        let secondaryForeground: Color = usesDarkChrome ? Color(koreHex: 0x8E8E93) : Color(koreHex: KorePalette.textSecondaryLight)
        let pillMaxWidth = min(340, max(120, detailWidth - 116))

        return KoreGlassContainer(spacing: 8) {
            HStack(spacing: 8) {
                Button {
                    shell.toggleSidebar()
                } label: {
                    Image(systemName: "sidebar.left")
                        .font(.system(size: 15, weight: .medium))
                        .foregroundStyle(primaryForeground)
                        .frame(width: 34, height: 34)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("ipad-sidebar-toggle", in: headerNS)
                .accessibilityLabel(shell.sidebarVisible ? "Hide Sidebar" : "Show Sidebar")

                // Liquid Glass Title Pill (height 36pt, capsule, spec §2.4)
                HStack(spacing: 8) {
                    IOSTabIconView(
                        kind: kind,
                        paneCount: paneCount,
                        size: 22,
                        cornerRadius: 6,
                        agentFocusStyle: false,
                        orientation: .vertical,
                        hasUnreadDot: hasUnread,
                        haloColor: usesDarkChrome ? IOSBlockPresentation.terminalSurfaceColor : Color(koreHex: KorePalette.cardLight)
                    )

                    VStack(alignment: .leading, spacing: 0) {
                        HStack(spacing: 4) {
                            Group {
                                if let cwd {
                                    Text("\(Text(title).font(.system(size: 13.5, weight: .semibold)).foregroundStyle(primaryForeground)) \(Text(cwd).font(.system(size: 13, weight: .regular)).foregroundStyle(secondaryForeground))")
                                } else {
                                    Text(title)
                                        .font(.system(size: 13.5, weight: .semibold))
                                        .foregroundStyle(primaryForeground)
                                }
                            }
                            .lineLimit(1)
                            .truncationMode(.tail)

                            if state == .working {
                                Image(systemName: "sparkle")
                                    .font(.system(size: 11, weight: .semibold))
                                    .foregroundStyle(Color(koreHex: 0xD9603B))
                                    .symbolEffect(.pulse, options: .repeating)
                            }
                        }

                        Text(sessionSubtitle)
                            .font(.system(size: 10.5, weight: .regular))
                            .foregroundStyle(secondaryForeground)
                            .lineLimit(1)
                    }
                }
                .padding(.horizontal, 10)
                .frame(height: 36)
                .frame(maxWidth: pillMaxWidth, alignment: .leading)
                .koreGlassSurface(.interactive(), in: .capsule)
                .koreGlassID("ipad-title-pill", in: headerNS)

                if let activeID = focusedBlockID {
                    Menu {
                        Button {
                            Task { await model.split(block: activeID, direction: "right") }
                        } label: {
                            Label("Split Right", systemImage: "rectangle.split.2x1")
                        }
                        Button {
                            Task { await model.split(block: activeID, direction: "down") }
                        } label: {
                            Label("Split Down", systemImage: "rectangle.split.1x2")
                        }
                        Button {
                            Task { await model.zoom(block: activeID) }
                        } label: {
                            let zoomed = model.effectiveZoomedBlock == activeID
                            Label(
                                zoomed ? "Unzoom Pane" : "Zoom Pane",
                                systemImage: zoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right"
                            )
                        }
                        Button {
                            Task { await model.createBlock() }
                        } label: {
                            Label("New Tab", systemImage: "plus.square")
                        }
                        Button {
                            withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                                shell.composerExpanded.toggle()
                            }
                        } label: {
                            Label(shell.composerExpanded ? "Hide Composer" : "Open Composer", systemImage: "text.bubble")
                        }

                        Divider()

                        Button {
                            UIPasteboard.general.string = IOSBlockPresentation.koreLink(sessionID: block?.sessionID, blockID: activeID)
                        } label: {
                            Label("Copy Tab Link", systemImage: "link")
                        }
                        Button {
                            UIPasteboard.general.string = IOSBlockPresentation.koreLink(sessionID: block?.sessionID)
                        } label: {
                            Label("Copy Session Link", systemImage: "doc.on.doc")
                        }
                        Button {
                            Task { await model.refresh() }
                        } label: {
                            Label("Refresh", systemImage: "arrow.clockwise")
                        }

                        Divider()

                        Button(role: .destructive) {
                            Task { await model.closeBlock(activeID) }
                        } label: {
                            Label("Close Pane", systemImage: "xmark")
                        }
                    } label: {
                        Image(systemName: "ellipsis")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundStyle(primaryForeground)
                            .frame(width: 34, height: 34)
                            .contentShape(Circle())
                    }
                    .koreGlassSurface(.interactive(), in: .circle)
                    .koreGlassID("ipad-tab-menu", in: headerNS)
                    .accessibilityLabel("Tab Menu")
                }
            }
        }
        .environment(\.colorScheme, usesDarkChrome ? .dark : colorScheme)
    }

    private var disconnectedDetail: some View {
        VStack(spacing: 16) {
            Image(systemName: "server.rack")
                .font(.system(size: 42, weight: .light))
                .foregroundStyle(.secondary)
            Text("Connect to a Remote Host")
                .font(.title3.weight(.semibold))
            Text("Your desktop split layout appears here as soon as you connect.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            Button("Connect to Remote Host") { onOpenConnect() }
                .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(
            Color(koreHex: colorScheme == .dark ? KorePalette.terminalDark : KorePalette.cardLight),
            in: RoundedRectangle(cornerRadius: 18, style: .continuous)
        )
    }

    private var emptyDetail: some View {
        VStack(spacing: 12) {
            Image(systemName: "terminal")
                .font(.system(size: 38, weight: .light))
                .foregroundStyle(.secondary)
            Text("No Active Panes")
                .font(.headline)
            Button("New Session") { Task { await model.createBlock() } }
                .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(
            Color(koreHex: colorScheme == .dark ? KorePalette.terminalDark : KorePalette.cardLight),
            in: RoundedRectangle(cornerRadius: 18, style: .continuous)
        )
    }
}

/// Renders one `KoreWindowView` on iPad using `KoreWindowLayout` (`Sources/KoreProtocol/LayoutGeometry.swift`).
struct IPadWindowLayoutView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.displayScale) private var displayScale

    let window: KoreWindowView
    let gutterColor: Color
    let headerOcclusionRect: CGRect
    let onSelectPane: (String) -> Void

    @State private var drag: (splitID: String, ratio: Double)?

    private let gutter: CGFloat = 6

    var body: some View {
        GeometryReader { geometry in
            let canvas = CGSize(width: geometry.size.width + gutter, height: geometry.size.height + gutter)
            let shown = drag.map { IOSWindowRatio.apply($0.ratio, toSplit: $0.splitID, in: window) } ?? window
            let layout = KoreWindowLayout(window: shown, size: canvas, dividerThickness: gutter + 10, scale: displayScale)

            // Reserve top clearance on every pane whose frame intersects the floating header bar.
            ZStack(alignment: .topLeading) {
                ForEach(layout.blocks, id: \.blockID) { item in
                    let frame = item.frame.insetBy(dx: gutter / 2, dy: gutter / 2)
                    let cardFrame = CGRect(
                        x: frame.minX - gutter / 2,
                        y: frame.minY - gutter / 2,
                        width: max(0, frame.width),
                        height: max(0, frame.height)
                    )
                    let headerClearance: CGFloat = (item.isZoomed || cardFrame.intersects(headerOcclusionRect))
                        ? max(0, headerOcclusionRect.maxY - cardFrame.minY)
                        : 0
                    let topRightButtonRect = CGRect(
                        x: cardFrame.maxX - 44,
                        y: cardFrame.minY + 10,
                        width: 34,
                        height: 34
                    )
                    let menuTopInset: CGFloat = topRightButtonRect.intersects(headerOcclusionRect)
                        ? max(10, headerClearance + 2)
                        : 10

                    IPadPaneCardView(
                        id: item.blockID,
                        headerClearance: headerClearance,
                        menuTopInset: menuTopInset,
                        onSelectPane: onSelectPane
                    )
                    .frame(width: cardFrame.width, height: cardFrame.height)
                    .shadow(color: item.layerKind == .floating ? .black.opacity(0.24) : .clear, radius: 14, y: 4)
                    .position(x: cardFrame.midX, y: cardFrame.midY)
                    .zIndex(Double(item.layerIndex) + (item.isZoomed ? 1000 : 0))
                }

                ForEach(layout.dividers, id: \.splitID) { divider in
                    let frame = divider.frame.offsetBy(dx: -gutter / 2, dy: -gutter / 2)
                    Rectangle()
                        .fill(Color.clear)
                        .contentShape(Rectangle())
                        .frame(width: frame.width, height: frame.height)
                        .position(x: frame.midX, y: frame.midY)
                        .zIndex(Double(divider.layerIndex) + 0.5)
                        .gesture(
                            DragGesture(minimumDistance: 2, coordinateSpace: .named("ipad-window"))
                                .onChanged { value in
                                    let point = CGPoint(x: value.location.x + gutter / 2, y: value.location.y + gutter / 2)
                                    drag = (divider.splitID, divider.ratio(at: point))
                                }
                                .onEnded { _ in
                                    guard let final = drag, final.splitID == divider.splitID else { return }
                                    Task {
                                        await model.resizeSplit(id: final.splitID, ratio: final.ratio)
                                        drag = nil
                                    }
                                }
                        )
                        .onTapGesture(count: 2) {
                            Task { await model.resizeSplit(id: divider.splitID, ratio: 0.5) }
                        }
                        .accessibilityLabel("Split Divider")
                }
            }
            .frame(width: geometry.size.width, height: geometry.size.height, alignment: .topLeading)
            .coordinateSpace(name: "ipad-window")
        }
    }
}

/// Rounded terminal card for iPad multi-pane split view (spec §2.4 / S6 & S8).
private struct IPadPaneCardView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String
    let headerClearance: CGFloat
    let menuTopInset: CGFloat
    let onSelectPane: (String) -> Void

    private var isFocused: Bool { model.selectedBlock == id }
    private var block: KoreBlock? { model.block(id) }

    var body: some View {
        ZStack(alignment: .topTrailing) {
            VStack(spacing: 0) {
                if headerClearance > 0 {
                    Color.clear.frame(height: headerClearance)
                }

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
                .padding(.horizontal, 10)
                .padding(.bottom, 8)
                .padding(.top, headerClearance > 0 ? 4 : 10)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }

            // Per-pane overflow button anchored top-right, pushed below the header when overlapping.
            Menu {
                Button {
                    Task { await model.split(block: id, direction: "right") }
                } label: {
                    Label("Split Right", systemImage: "rectangle.split.2x1")
                }
                Button {
                    Task { await model.split(block: id, direction: "down") }
                } label: {
                    Label("Split Down", systemImage: "rectangle.split.1x2")
                }
                Button {
                    Task { await model.zoom(block: id) }
                } label: {
                    let zoomed = model.effectiveZoomedBlock == id
                    Label(
                        zoomed ? "Unzoom Pane" : "Zoom Pane",
                        systemImage: zoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right"
                    )
                }
                Divider()
                Button {
                    UIPasteboard.general.string = IOSBlockPresentation.koreLink(sessionID: block?.sessionID, blockID: id)
                } label: {
                    Label("Copy Tab Link", systemImage: "link")
                }
                Button(role: .destructive) {
                    Task { await model.closeBlock(id) }
                } label: {
                    Label("Close Pane", systemImage: "xmark")
                }
            } label: {
                Image(systemName: "ellipsis")
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(Color(koreHex: 0x8E8E93))
                    .frame(width: 32, height: 32)
                    .contentShape(Rectangle())
            }
            .padding(.top, menuTopInset)
            .padding(.trailing, 10)
            .accessibilityLabel("Pane Actions")
        }
        .background(IOSBlockPresentation.terminalSurfaceColor)
        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .strokeBorder(
                    isFocused ? Color(koreHex: KorePalette.accent).opacity(0.65) : Color.white.opacity(0.08),
                    lineWidth: isFocused ? 1.5 : 0.5
                )
        )
        .environment(\.colorScheme, .dark)
        .simultaneousGesture(TapGesture().onEnded {
            onSelectPane(id)
        })
    }
}

/// Live preview helper applying a dragged split ratio to `KoreWindowView`.
private enum IOSWindowRatio {
    static func apply(_ ratio: Double, toSplit splitID: String, in window: KoreWindowView) -> KoreWindowView {
        var window = window
        for index in window.layers.indices {
            if let layout = window.layers[index].layout {
                window.layers[index].layout = apply(ratio, toSplit: splitID, in: layout, rect: layout.rect)
            }
        }
        return window
    }

    private static func apply(_ ratio: Double, toSplit splitID: String, in node: KoreViewLayoutNode, rect: KoreRect) -> KoreViewLayoutNode {
        var node = node
        node.rect = rect
        guard var split = node.split else { return node }
        if split.splitID == splitID { split.ratio = ratio }
        let (before, after) = rect.split(split.direction, ratio: split.ratio)
        split.before = apply(ratio, toSplit: splitID, in: split.before, rect: before)
        split.after = apply(ratio, toSplit: splitID, in: split.after, rect: after)
        node.split = split
        return node
    }
}
#endif
