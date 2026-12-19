#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// iPadOS split workspace matching rex-ios-ui-spec §2.4 / S6 & S8:
/// - Collapsible `284pt` sidebar reusing `IOSSessionsListView(style: .ipadSidebar)`.
/// - Multi-pane split detail driven directly by `KoreWindowLayout` (`Sources/KoreProtocol/LayoutGeometry.swift`).
/// - Rounded `18pt` pane cards over `6pt` gutters, draggable split dividers, per-pane top-right `...` menu.
/// - Floating top-left `KoreGlassContainer` header bar: circular `sidebar.left` toggle +
///   Liquid Glass Title Pill (stacked icon, bold title + dim cwd + spinner, session subtitle) +
///   circular `ellipsis` tab menu.
struct IPadWorkspaceView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.colorScheme) private var colorScheme

    let onOpenSettings: () -> Void
    let onOpenConnect: () -> Void

    @State private var sidebarVisible = true
    @Namespace private var headerNS

    private var gutterColor: Color {
        colorScheme == .dark ? Color.black : Color(koreHex: 0xEBEBF0)
    }

    private var focusedBlockID: String? {
        model.selectedBlock ?? model.blocks.first?.id
    }

    private var focusedBlock: KoreBlock? {
        focusedBlockID.flatMap(model.block(_:))
    }

    var body: some View {
        HStack(spacing: 0) {
            if sidebarVisible {
                IOSSessionsListView(
                    style: .ipadSidebar,
                    onSelectBlock: { id in
                        if let sid = model.block(id)?.sessionID, sid != model.selectedSession {
                            model.select(session: sid)
                        }
                        model.select(block: id)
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
        .animation(.spring(response: 0.28, dampingFraction: 0.88), value: sidebarVisible)
        .onAppear {
            IOSWorkspaceActions.shared.toggleSidebar = {
                withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                    sidebarVisible.toggle()
                }
            }
        }
        .onDisappear {
            IOSWorkspaceActions.shared.toggleSidebar = nil
        }
    }

    // MARK: - Detail Multi-Pane Workspace

    @ViewBuilder
    private var detailWorkspace: some View {
        ZStack(alignment: .topLeading) {
            if !model.connected {
                disconnectedDetail
            } else if let window = model.objectModel?.view.windows.first, !window.blockIDs.isEmpty {
                IPadWindowLayoutView(window: window, gutterColor: gutterColor)
            } else if let id = focusedBlockID {
                IPadPaneCardView(id: id, reserveTitlePillSpace: true)
            } else {
                emptyDetail
            }

            floatingDetailHeaderBar
                .padding(.top, 12)
                .padding(.leading, 12)
        }
        .padding(6)
    }

    // MARK: - Floating Detail Header Bar + Liquid Glass Title Pill (Spec §1.3 & §2.4 / S6, S8)

    private var floatingDetailHeaderBar: some View {
        let id = focusedBlockID ?? ""
        let block = focusedBlock
        let title = IOSBlockPresentation.displayTitle(block, fallback: model.connected ? "Terminal" : "Kore")
        let cwd = IOSBlockPresentation.abbreviatedCwd(block)
        let kind = IOSProgramKind(block: block)
        let state = IOSActivityState(block: block, pane: model.terminalPanes[id])
        let paneCount = model.objectModel?.view.windows.first?.blockIDs.count ?? max(1, model.blocks.count)
        let sessionSubtitle = (block?.sessionID ?? model.selectedSession)
            .map(IOSBlockPresentation.sessionDisplayName)
            ?? IOSBlockPresentation.hostDisplayName(model.host)

        return KoreGlassContainer(spacing: 8) {
            HStack(spacing: 8) {
                Button {
                    withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                        sidebarVisible.toggle()
                    }
                } label: {
                    Image(systemName: "sidebar.left")
                        .font(.system(size: 15, weight: .medium))
                        .foregroundStyle(.white)
                        .frame(width: 34, height: 34)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("ipad-sidebar-toggle", in: headerNS)
                .accessibilityLabel(sidebarVisible ? "Hide Sidebar" : "Show Sidebar")

                // Liquid Glass Title Pill (height 36pt, capsule, spec §2.4)
                HStack(spacing: 8) {
                    IOSTabIconView(
                        kind: kind,
                        paneCount: paneCount,
                        size: 22,
                        cornerRadius: 6,
                        agentFocusStyle: false,
                        orientation: .vertical,
                        hasUnreadDot: state?.needsAttention == true,
                        haloColor: IOSBlockPresentation.terminalSurfaceColor
                    )

                    VStack(alignment: .leading, spacing: 0) {
                        HStack(spacing: 4) {
                            Group {
                                if let cwd {
                                    (
                                        Text(title)
                                            .font(.system(size: 13.5, weight: .semibold))
                                            .foregroundColor(.white)
                                        + Text(" " + cwd)
                                            .font(.system(size: 13, weight: .regular))
                                            .foregroundColor(Color(koreHex: 0x8E8E93))
                                    )
                                } else {
                                    Text(title)
                                        .font(.system(size: 13.5, weight: .semibold))
                                        .foregroundStyle(.white)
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
                            .foregroundStyle(Color(koreHex: 0x8E8E93))
                            .lineLimit(1)
                    }
                }
                .padding(.horizontal, 10)
                .frame(height: 36)
                .frame(maxWidth: 340, alignment: .leading)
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

                        Divider()

                        Button {
                            UIPasteboard.general.string = "kore://session/\(block?.sessionID ?? "")?block=\(activeID)"
                        } label: {
                            Label("Copy Tab Link", systemImage: "link")
                        }
                        Button {
                            UIPasteboard.general.string = "kore://session/\(block?.sessionID ?? "")"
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
                            .foregroundStyle(.white)
                            .frame(width: 34, height: 34)
                            .contentShape(Circle())
                    }
                    .koreGlassSurface(.interactive(), in: .circle)
                    .koreGlassID("ipad-tab-menu", in: headerNS)
                    .accessibilityLabel("Tab Menu")
                }
            }
        }
        .preferredColorScheme(.dark)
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

    @State private var drag: (splitID: String, ratio: Double)?

    private let gutter: CGFloat = 6

    var body: some View {
        GeometryReader { geometry in
            let canvas = CGSize(width: geometry.size.width + gutter, height: geometry.size.height + gutter)
            let shown = drag.map { IOSWindowRatio.apply($0.ratio, toSplit: $0.splitID, in: window) } ?? window
            let layout = KoreWindowLayout(window: shown, size: canvas, dividerThickness: gutter + 10, scale: displayScale)

            // Reserve top clearance for the floating header bar only on panes touching the top-left corner.
            ZStack(alignment: .topLeading) {
                ForEach(layout.blocks, id: \.blockID) { item in
                    let frame = item.frame.insetBy(dx: gutter / 2, dy: gutter / 2)
                    let isTopLeft = item.isZoomed || (item.rect.x < 0.01 && item.rect.y < 0.01)
                    IPadPaneCardView(id: item.blockID, reserveTitlePillSpace: isTopLeft)
                        .frame(width: max(0, frame.width), height: max(0, frame.height))
                        .shadow(color: item.layerKind == .floating ? .black.opacity(0.24) : .clear, radius: 14, y: 4)
                        .position(x: frame.midX - gutter / 2, y: frame.midY - gutter / 2)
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
    let reserveTitlePillSpace: Bool

    private var isFocused: Bool { model.selectedBlock == id }
    private var block: KoreBlock? { model.block(id) }

    var body: some View {
        ZStack(alignment: .topTrailing) {
            VStack(spacing: 0) {
                if reserveTitlePillSpace {
                    Color.clear.frame(height: 50)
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
                .padding(.top, reserveTitlePillSpace ? 0 : 10)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }

            // Per-pane overflow button anchored top-right (spec §2.4 / S6, S8).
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
                    UIPasteboard.general.string = "kore://session/\(block?.sessionID ?? "")?block=\(id)"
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
            .padding(.top, 10)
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
        .simultaneousGesture(TapGesture().onEnded {
            if let sid = block?.sessionID, sid != model.selectedSession {
                model.select(session: sid)
            }
            model.select(block: id)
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
