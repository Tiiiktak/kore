#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// iPadOS workspace matching rex-ios-ui-spec §2.4 / S6 & S8, with portrait & narrow-column
/// adaptation:
/// - Collapsible `284pt` sidebar reusing `IOSSessionsListView(style: .ipadSidebar)`, hidden by
///   default in portrait and toggleable at any time.
/// - Multi-pane split detail driven by `KoreWindowLayout` when every pane fits at least 40
///   columns at the current terminal font size.
/// - When any pane in the split would fall below 40 columns, switches THAT window to the
///   phone's one-pane horizontal pager and bottom Liquid Glass pane-switcher dock, reporting
///   only the visible pane's real size so narrow layouts never shrink other clients' panes.
/// - Per-window active pane selection (`shell.activeBlockID`) and per-scene sticky Ctrl.
struct IPadWorkspaceView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @ObservedObject private var keyboardObserver = IOSKeyboardObserver.shared
    @ObservedObject private var unreadTracker = IOSUnreadTracker.shared
    @ObservedObject private var lifecycle = IOSAppLifecycleCoordinator.shared
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.displayScale) private var displayScale
    @Environment(\.koreTerminalFont) private var terminalFont

    let onOpenSettings: () -> Void
    let onOpenConnect: () -> Void

    @Namespace private var headerNS
    @State private var headerSize = CGSize(width: 360, height: 36)
    @State private var overrideCompactPager = false

    static let minimumMultiPaneColumns = 40
    private static let paneGutter: CGFloat = 6

    private var gutterColor: Color {
        colorScheme == .dark ? Color.black : Color(koreHex: 0xEBEBF0)
    }

    private var focusedBlockID: String? {
        if let active = shell.activeBlockID, model.block(active) != nil {
            return active
        }
        return model.selectedBlock ?? model.allPaneIDs.first
    }

    private var focusedBlock: KorePaneInfo? {
        focusedBlockID.flatMap(model.block(_:))
    }

    /// The tab (window) this scene shows: the one placing its focused pane.
    private var shownWindow: KoreWindowView? {
        model.windowView(containing: focusedBlockID) ?? model.selectedWindow
    }

    private var viewedBlockSignature: String {
        guard let block = focusedBlock else { return "" }
        return "\(block.id)|\(block.title)|\(block.activity ?? "")"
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

    private var estimatedCellSize: CGSize {
        let measured = KoreTerminalFont(
            name: terminalFont.name,
            pointSize: terminalFont.size,
            scale: max(1, displayScale)
        ).metrics.pointSize
        let width = measured.width > 0 ? measured.width : max(6, terminalFont.size * 0.6)
        let height = measured.height > 0 ? measured.height : max(12, terminalFont.size * 1.2)
        return CGSize(width: width, height: height)
    }

    private var estimatedCellWidth: CGFloat {
        estimatedCellSize.width
    }

    var body: some View {
        HStack(spacing: 0) {
            if shell.sidebarVisible {
                IOSWebGlassSidebarView(
                    shell: shell,
                    selectedBlockID: focusedBlockID,
                    onSelectBlock: { id in
                        selectPane(id)
                    },
                    onOpenSettings: onOpenSettings,
                    onOpenConnect: onOpenConnect,
                    onCollapse: { shell.toggleSidebar() }
                )
                .frame(width: 264)
                .transition(.move(edge: .leading))

                Rectangle()
                    .fill(gutterColor)
                    .frame(width: Self.paneGutter)
                    .ignoresSafeArea()
            }

            detailWorkspace
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .overlay {
            if shell.showCommandPalette {
                IPadCommandPaletteOverlay(shell: shell)
                    .transition(.opacity.combined(with: .scale(scale: 0.96)))
            } else if shell.showSessionSwitcher {
                IPadQuickSessionSwitcherOverlay(shell: shell) { blockID in
                    selectPane(blockID)
                }
                .transition(.opacity.combined(with: .scale(scale: 0.96)))
            }
        }
        .background(LuminousGlassBackdrop(ignoresSafeArea: true))
        .onGeometryChange(for: CGSize.self) { proxy in
            proxy.size
        } action: { newSize in
            shell.applyLayoutSize(newSize)
        }
        .animation(.spring(response: 0.28, dampingFraction: 0.88), value: shell.sidebarVisible)
        .onAppear {
            shell.reconcileSelection(in: model)
            markFocusedBlockViewedIfActive()
        }
        .onChange(of: viewedBlockSignature) { _, _ in
            markFocusedBlockViewedIfActive()
        }
        .onChange(of: scenePhase) { _, newPhase in
            if newPhase == .active {
                markFocusedBlockViewedIfActive()
            }
        }
    }

    private func markFocusedBlockViewedIfActive() {
        guard scenePhase == .active, let block = focusedBlock else { return }
        unreadTracker.markViewed(block: block)
    }

    private func selectPane(_ id: String, focusTerminal: Bool = true) {
        shell.select(block: id, in: model, focusTerminal: focusTerminal)
    }

    /// Returns true when laying out `window` in `detailSize` would squeeze any pane below
    /// `minimumMultiPaneColumns` (~40 columns), triggering the one-pane pager + dock fallback.
    private func shouldUseCompactPager(for window: KoreWindowView, in detailSize: CGSize) -> Bool {
        guard detailSize.width > 0 else { return false }
        let gutter = Self.paneGutter
        let canvas = CGSize(width: detailSize.width + gutter, height: max(1, detailSize.height) + gutter)
        let layout = KoreWindowLayout(window: window, size: canvas, dividerThickness: gutter + 10, scale: displayScale)
        guard layout.blocks.count > 1, layout.zoomedBlockID == nil else {
            return false
        }
        let cellWidth = estimatedCellWidth
        let horizontalChrome = 20 + 2 * KoreMetalTerminalView.contentInset
        for item in layout.blocks {
            let cardWidth = max(0, item.frame.width - gutter)
            let innerWidth = max(0, cardWidth - horizontalChrome)
            let cols = Int(floor(innerWidth / cellWidth))
            if cols < Self.minimumMultiPaneColumns {
                return true
            }
        }
        return false
    }

    // MARK: - Detail Workspace (Multi-Pane Split or Narrow-Column Pager)

    @ViewBuilder
    private var detailWorkspace: some View {
        GeometryReader { detailProxy in
            let detailSize = detailProxy.size
            let window = shownWindow
            let paneIDs = window?.blockIDs ?? []
            let layoutWouldUsePager = model.connected
                && window != nil
                && !(window?.blockIDs.isEmpty ?? true)
                && shouldUseCompactPager(for: window!, in: detailSize)
            let usePager = layoutWouldUsePager && !overrideCompactPager

            ZStack(alignment: .topLeading) {
                if !model.connected {
                    IOSWebGlassConnectScreen()
                        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
                } else if shell.mainView == .overview {
                    IOSOverviewDashboardView(
                        shell: shell,
                        compact: false,
                        onSelectBlock: { id in
                            shell.mainView = .workspace
                            selectPane(id)
                        }
                    )
                    .background { LuminousGlassBackdrop(ignoresSafeArea: false) }
                    .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
                } else if let window, !window.blockIDs.isEmpty {
                    if usePager {
                        iPadCompactPager(paneIDs: window.blockIDs, detailWidth: detailSize.width)
                    } else {
                        IPadWindowLayoutView(
                            window: window,
                            focusedBlockID: focusedBlockID,
                            stickyModifiers: shell.stickyModifiers,
                            gutterColor: gutterColor,
                            headerOcclusionRect: headerOcclusionRect,
                            cellSize: estimatedCellSize,
                            minimumColsToReport: window.blockIDs.count > 1 && window.zoomedBlockID == nil
                                ? Self.minimumMultiPaneColumns
                                : 20,
                            onSelectPane: { selectPane($0) }
                        )
                    }
                } else if let id = focusedBlockID {
                    IPadPaneCardView(
                        id: id,
                        isFocused: true,
                        stickyModifiers: shell.stickyModifiers,
                        reportsSize: true,
                        minimumColsToReport: 20,
                        headerClearance: headerOcclusionRect.maxY,
                        menuTopInset: 10,
                        showPaneMenu: false,
                        onSelectPane: { selectPane($0) }
                    )
                } else {
                    emptyDetail
                }

                if model.connected && shell.mainView == .workspace {
                    floatingDetailHeaderBar(
                        detailWidth: detailSize.width,
                        layoutWouldUsePager: layoutWouldUsePager,
                        usePager: usePager
                    )
                        .onGeometryChange(for: CGSize.self) { proxy in
                            proxy.size
                        } action: { newSize in
                            if newSize.width > 0 && newSize.height > 0 {
                                headerSize = newSize
                            }
                        }
                        .padding(.top, 12)
                        .padding(.leading, 12)

                    if let focusedBlockID, shell.findBarBlockID == focusedBlockID {
                        let findTopOffset: CGFloat = detailSize.width < 760 ? (headerOcclusionRect.maxY + 6) : 12
                        IOSInlineFindBar(shell: shell)
                            .frame(maxWidth: 360)
                            .padding(.top, findTopOffset)
                            .padding(.trailing, 14)
                            .frame(maxWidth: .infinity, alignment: .trailing)
                            .transition(.move(edge: .top).combined(with: .opacity))
                    }
                }

                VStack(spacing: 6) {
                    IOSConnectionStatusBanner()
                }
                .padding(.top, headerOcclusionRect.maxY + 4)
                .padding(.horizontal, 16)
                .frame(maxWidth: 460)
                .frame(maxWidth: .infinity, alignment: .trailing)

                if model.connected && shell.mainView == .workspace,
                   let window, let sessionID = focusedBlock?.sessionID ?? model.selectedSession {
                    let minimized = window.layers.filter { $0.kind == .floating && $0.state == .minimized }
                    if !minimized.isEmpty {
                        IPadMinimizedFloatingDock(sessionID: sessionID, layers: minimized) { layer in
                            Task {
                                await model.setLayerState(session: sessionID, layer: layer.layerID, state: .normal)
                                await model.raiseLayer(session: sessionID, layer: layer.layerID)
                                if let first = layer.blocks.first?.blockID {
                                    selectPane(first)
                                }
                            }
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomTrailing)
                    }
                }

                if let undoBanner = model.undoBanner {
                    IOSUndoCloseBanner(banner: undoBanner)
                        .padding(.bottom, 16)
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                }
            }
            .animation(.spring(response: 0.28, dampingFraction: 0.86), value: model.undoBanner)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .onChange(of: layoutWouldUsePager) { _, wouldUsePager in
                if !wouldUsePager && overrideCompactPager {
                    overrideCompactPager = false
                }
            }
            .koreSafeAreaBar(edge: .bottom) {
                if shell.composerExpanded, let activeID = focusedBlockID, model.connected {
                    IOSComposerBar(
                        onSubmitPaste: { payload in
                            shell.submitComposerPaste(payload, blockID: activeID, model: model)
                        },
                        onClose: {
                            shell.isComposerFocused = false
                            withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                                shell.composerExpanded = false
                            }
                            IOSTerminalFocusCoordinator.shared.restoreFocusToActivePane(in: shell.window)
                        },
                        onFocusChange: { shell.isComposerFocused = $0 }
                    )
                    .padding(.bottom, 6)
                } else if usePager && !keyboardObserver.isVisible && !paneIDs.isEmpty,
                          let activeID = focusedBlockID {
                    if shell.showKeyRowBar {
                        IOSKeyboardKeyRowBar(
                            sticky: shell.stickyModifiers,
                            composerExpanded: $shell.composerExpanded,
                            onKey: { event in
                                model.sendTerminalKey(blockID: activeID, event)
                            },
                            onPaste: {
                                if let pasted = UIPasteboard.general.string {
                                    model.sendTerminalPaste(blockID: activeID, pasted)
                                }
                            },
                            onDismiss: {
                                withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                                    shell.showKeyRowBar = false
                                }
                            }
                        )
                    } else {
                        IOSPaneSwitcherDock(
                            paneIDs: paneIDs,
                            activeBlockID: activeID,
                            isBusy: model.busy,
                            onSelectPane: { id in
                                selectPane(id)
                            },
                            onAddPane: {
                                Task { await splitFocusedPane(direction: "right") }
                            },
                            onShowKeyRow: {
                                withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                                    shell.showKeyRowBar = true
                                }
                            }
                        )
                        .padding(.bottom, 10)
                    }
                }
            }
        }
        .padding(Self.paneGutter)
    }

    private func iPadCompactPager(paneIDs: [String], detailWidth: CGFloat) -> some View {
        let active = (focusedBlockID.flatMap { paneIDs.contains($0) ? $0 : nil }) ?? paneIDs.first ?? ""
        let topRightOverlaps = (detailWidth - 44) < headerOcclusionRect.maxX
        let menuTopInset: CGFloat = topRightOverlaps ? max(10, headerOcclusionRect.maxY + 2) : 10
        let binding = Binding<String>(
            get: { active },
            set: { newID in
                if shell.activeBlockID != newID {
                    selectPane(newID)
                }
            }
        )
        return TabView(selection: binding) {
            ForEach(paneIDs, id: \.self) { id in
                let isVisible = (id == active)
                IPadPaneCardView(
                    id: id,
                    isFocused: isVisible,
                    stickyModifiers: shell.stickyModifiers,
                    reportsSize: isVisible,
                    minimumColsToReport: 20,
                    headerClearance: headerOcclusionRect.maxY,
                    menuTopInset: menuTopInset,
                    showPaneMenu: false,
                    onSelectPane: { selectPane($0) }
                )
                .tag(id)
            }
        }
        .tabViewStyle(.page(indexDisplayMode: .never))
    }

    private func splitFocusedPane(direction: String) async {
        guard let activeID = focusedBlockID else { return }
        await model.split(block: activeID, direction: direction)
        if let created = model.selectedBlock {
            selectPane(created)
        }
    }

    // MARK: - Floating Detail Header Bar + Liquid Glass Title Pill (Spec §1.3 & §2.4 / S6, S8)

    private func floatingDetailHeaderBar(
        detailWidth: CGFloat,
        layoutWouldUsePager: Bool,
        usePager: Bool
    ) -> some View {
        let id = focusedBlockID ?? ""
        let block = focusedBlock
        let title = IOSBlockPresentation.displayTitle(block, fallback: model.connected ? "Terminal" : "Kore")
        let cwd = IOSBlockPresentation.abbreviatedCwd(block)
        let kind = IOSProgramKind(block: block)
        let state = IOSActivityState(block: block, pane: model.livePanes.paneState(for: id))
        let hasUnread = unreadTracker.hasUnreadAttention(
            block: block,
            pane: model.livePanes.paneState(for: id),
            isCurrentlyViewed: scenePhase == .active
        )
        let paneCount = max(1, shownWindow?.blockIDs.count ?? 1)
        let sessionSubtitle = IOSBlockPresentation.sessionTitle(block?.sessionID ?? shell.selectedSessionID ?? model.selectedSession, model: model)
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
                            Task { await splitFocusedPane(direction: "right") }
                        } label: {
                            Label("Split Right", systemImage: "rectangle.split.2x1")
                        }
                        Button {
                            Task { await splitFocusedPane(direction: "down") }
                        } label: {
                            Label("Split Down", systemImage: "rectangle.split.1x2")
                        }
                        Button {
                            Task { await model.zoom(block: activeID) }
                        } label: {
                            let zoomed = model.zoomedBlock(inWindowOf: activeID) == activeID
                            Label(
                                zoomed ? "Unzoom Pane" : "Zoom Pane",
                                systemImage: zoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right"
                            )
                        }
                        let isFloating = block?.layerKind == .floating
                        Button {
                            Task { await model.toggleFloat(block: activeID) }
                        } label: {
                            Label(
                                isFloating ? "Dock Pane" : "Float Pane",
                                systemImage: isFloating ? "rectangle.inset.filled" : "macwindow.on.rectangle"
                            )
                        }
                        .disabled(!isFloating && (shownWindow?.blockIDs.count ?? 0) < 2)
                        Button {
                            Task { await model.newFloatingLayer() }
                        } label: {
                            Label("New Floating Pane", systemImage: "plus.rectangle.on.rectangle")
                        }
                        if isFloating {
                            Button {
                                Task { await model.toggleMinimizeFloating(block: activeID) }
                            } label: {
                                Label("Minimize Floating Pane", systemImage: "minus.rectangle")
                            }
                        }
                        Divider()
                        Button {
                            withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                if shell.findBarBlockID == activeID {
                                    shell.closeFind()
                                } else {
                                    shell.openFind(for: activeID, in: model)
                                }
                            }
                        } label: {
                            Label(shell.findBarBlockID == activeID ? ShellL10n.tr("pane.find.close") : ShellL10n.tr("pane.find.placeholder"), systemImage: "magnifyingglass")
                        }
                        Button {
                            withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                                shell.showCommandPalette = true
                            }
                        } label: {
                            Label("Command Palette…", systemImage: "command")
                        }
                        Button {
                            withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                                shell.showSessionSwitcher = true
                            }
                        } label: {
                            Label("Switch Session or Tab…", systemImage: "rectangle.stack")
                        }
                        Button {
                            Task {
                                await model.newTab(besideBlock: activeID)
                                if let created = model.selectedBlock {
                                    selectPane(created)
                                }
                            }
                        } label: {
                            Label("New Tab", systemImage: "plus.square")
                        }
                        if layoutWouldUsePager {
                            Button {
                                withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                                    overrideCompactPager.toggle()
                                }
                            } label: {
                                Label(
                                    usePager ? "Show Split Layout" : "Use Single-Pane Pager",
                                    systemImage: usePager ? "rectangle.split.2x1" : "rectangle.stack"
                                )
                            }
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

    private var canRetrySavedHost: Bool {
        !model.connected && (!model.address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || IOSHostStore.shared.hasSavedHost)
    }

    private var disconnectedDetail: some View {
        VStack(spacing: 16) {
            Image(systemName: "server.rack")
                .font(.system(size: 42, weight: .light))
                .foregroundStyle(.secondary)
            Text(lifecycle.isRetryingLaunchConnect ? "Reconnecting to Remote Host…" : "Connect to a Remote Host")
                .font(.title3.weight(.semibold))
            Text(model.error ?? "Your desktop split layout appears here as soon as you connect.")
                .font(.subheadline)
                .foregroundStyle(model.error != nil ? Color.orange : Color.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 24)
            HStack(spacing: 12) {
                if canRetrySavedHost {
                    Button(model.busy ? "Connecting…" : "Retry") {
                        lifecycle.retryNow()
                    }
                    .koreGlassButton()
                    .disabled(model.busy)
                }
                Button("Connect to Remote Host") { onOpenConnect() }
                    .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
            }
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
            Button("New Session") { Task { await model.newSession() } }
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
    let focusedBlockID: String?
    let stickyModifiers: IOSStickyModifierState
    let gutterColor: Color
    let headerOcclusionRect: CGRect
    let cellSize: CGSize
    let minimumColsToReport: Int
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
                        isFocused: focusedBlockID == item.blockID,
                        stickyModifiers: stickyModifiers,
                        reportsSize: true,
                        minimumColsToReport: minimumColsToReport,
                        headerClearance: headerClearance,
                        menuTopInset: menuTopInset,
                        showPaneMenu: layout.blocks.count > 1 && focusedBlockID != item.blockID,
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
                                    let raw = divider.ratio(at: point)
                                    let clamped = IOSWindowRatio.clampedRatio(
                                        raw,
                                        for: divider,
                                        in: window,
                                        minimumCols: IPadWorkspaceView.minimumMultiPaneColumns,
                                        cellSize: cellSize,
                                        gutter: gutter
                                    )
                                    drag = (divider.splitID, clamped)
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
                            let reset = IOSWindowRatio.clampedRatio(
                                0.5,
                                for: divider,
                                in: window,
                                minimumCols: IPadWorkspaceView.minimumMultiPaneColumns,
                                cellSize: cellSize,
                                gutter: gutter
                            )
                            Task { await model.resizeSplit(id: divider.splitID, ratio: reset) }
                        }
                        .accessibilityLabel("Split Divider")
                }
            }
            .frame(width: geometry.size.width, height: geometry.size.height, alignment: .topLeading)
            .coordinateSpace(name: "ipad-window")
        }
    }
}

/// Rounded terminal card for iPad multi-pane split and compact pager views (spec §2.4 / S6 & S8).
private struct IPadPaneCardView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String
    let isFocused: Bool
    let stickyModifiers: IOSStickyModifierState
    let reportsSize: Bool
    let minimumColsToReport: Int
    let headerClearance: CGFloat
    let menuTopInset: CGFloat
    var showPaneMenu: Bool = true
    let onSelectPane: (String) -> Void

    private var block: KorePaneInfo? { model.block(id) }

    var body: some View {
        ZStack(alignment: .topTrailing) {
            VStack(spacing: 0) {
                if headerClearance > 0 {
                    Color.clear.frame(height: headerClearance)
                }

                switch block?.panelKind ?? .terminal {
                case .terminal:
                    IOSTerminalPaneView(
                        id: id,
                        isActive: isFocused,
                        stickyModifiers: stickyModifiers,
                        reportsSize: reportsSize,
                        minimumColsToReport: minimumColsToReport,
                        onActivate: { onSelectPane(id) }
                    )
                    .padding(.horizontal, 10)
                    .padding(.bottom, 8)
                    .padding(.top, headerClearance > 0 ? 4 : 10)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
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
                case .browser:
                    EmbeddedBrowserView(
                        initialURL: block?.panelBrowserURL ?? "",
                        embeddedInPane: true,
                        onURLChanged: { newURL in
                            Task { await model.updateBlockConfig(id, config: ["url": .string(newURL)]) }
                        }
                    )
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                case .custom(let flavor):
                    VStack(spacing: 8) {
                        Image(systemName: "puzzlepiece.extension")
                            .font(.system(size: 26, weight: .light))
                            .foregroundStyle(.secondary)
                        Text(flavor)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }

            if showPaneMenu {
                // Per-pane overflow button for unfocused sibling panes, pushed below the header when overlapping.
                Menu {
                    Button {
                        Task { await model.split(block: id, direction: "right") }
                    } label: {
                        Label(ShellL10n.tr("panel.context.split_right"), systemImage: "rectangle.split.2x1")
                    }
                    Button {
                        Task { await model.split(block: id, direction: "down") }
                    } label: {
                        Label(ShellL10n.tr("panel.context.split_down"), systemImage: "rectangle.split.1x2")
                    }
                    Button {
                        let cwd = block?.cwd.isEmpty == false ? block!.cwd : "~"
                        Task { _ = await model.splitBlock(id, direction: .horizontal, side: .after, flavor: .file, panelConfig: ["path": .string(cwd)]) }
                    } label: {
                        Label(ShellL10n.tr("panel.action.split_right_file"), systemImage: "folder")
                    }
                    Button {
                        Task { _ = await model.splitBlock(id, direction: .horizontal, side: .after, flavor: .browser) }
                    } label: {
                        Label(ShellL10n.tr("panel.action.split_right_browser"), systemImage: "globe")
                    }
                    Button {
                        Task { await model.zoom(block: id) }
                    } label: {
                        let zoomed = model.zoomedBlock(inWindowOf: id) == id
                        Label(
                            zoomed ? ShellL10n.tr("panel.context.restore") : ShellL10n.tr("panel.context.zoom"),
                            systemImage: zoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right"
                        )
                    }
                    Divider()
                    Button {
                        UIPasteboard.general.string = IOSBlockPresentation.koreLink(sessionID: block?.sessionID, blockID: id)
                    } label: {
                        Label(ShellL10n.tr("ipad.copy_tab_link"), systemImage: "link")
                    }
                    Button(role: .destructive) {
                        Task { await model.closeBlock(id) }
                    } label: {
                        Label(ShellL10n.tr("panel.context.close"), systemImage: "xmark")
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

/// Live preview & divider-clamping helper for `KoreWindowView`.
private enum IOSWindowRatio {
    /// Clamps a dragged split ratio so no leaf pane drops below `minimumCols` columns
    /// (preventing a divider drag from collapsing the workspace into the compact pager).
    static func clampedRatio(
        _ proposed: Double,
        for divider: KoreDividerFrame,
        in window: KoreWindowView,
        minimumCols: Int,
        cellSize: CGSize,
        gutter: CGFloat
    ) -> Double {
        let baseClamped = min(max(proposed, 0.05), 0.95)
        guard let split = findSplit(divider.splitID, in: window) else { return baseClamped }

        switch divider.direction {
        case .horizontal:
            let splitWidth = divider.splitFrame.width
            guard splitWidth > 0 else { return baseClamped }
            let horizontalChrome = 20 + 2 * KoreMetalTerminalView.contentInset
            // +1pt safety margin guards against pixel snapping rounding a pane to 39 cols.
            let minLeafWidth = ceil(CGFloat(minimumCols) * cellSize.width) + horizontalChrome + gutter + 1
            let beforeMin = minimumWidth(of: split.before, minLeafWidth: minLeafWidth)
            let afterMin = minimumWidth(of: split.after, minLeafWidth: minLeafWidth)
            let lo = max(0.05, Double(beforeMin / splitWidth))
            let hi = min(0.95, 1.0 - Double(afterMin / splitWidth))
            guard lo <= hi else { return baseClamped }
            return min(max(baseClamped, lo), hi)

        case .vertical:
            let splitHeight = divider.splitFrame.height
            guard splitHeight > 0 else { return baseClamped }
            let verticalChrome = 18 + 2 * KoreMetalTerminalView.contentInset
            let minLeafHeight = ceil(5 * cellSize.height) + verticalChrome + gutter + 1
            let beforeMin = minimumHeight(of: split.before, minLeafHeight: minLeafHeight)
            let afterMin = minimumHeight(of: split.after, minLeafHeight: minLeafHeight)
            let lo = max(0.05, Double(beforeMin / splitHeight))
            let hi = min(0.95, 1.0 - Double(afterMin / splitHeight))
            guard lo <= hi else { return baseClamped }
            return min(max(baseClamped, lo), hi)
        }
    }

    private static func findSplit(_ splitID: String, in window: KoreWindowView) -> KoreViewSplit? {
        for layer in window.layers {
            if let root = layer.layout, let found = findSplit(splitID, in: root) {
                return found
            }
        }
        return nil
    }

    private static func findSplit(_ splitID: String, in node: KoreViewLayoutNode) -> KoreViewSplit? {
        guard let split = node.split else { return nil }
        if split.splitID == splitID { return split }
        return findSplit(splitID, in: split.before) ?? findSplit(splitID, in: split.after)
    }

    private static func minimumWidth(of node: KoreViewLayoutNode, minLeafWidth: CGFloat) -> CGFloat {
        guard let split = node.split else { return minLeafWidth }
        let before = minimumWidth(of: split.before, minLeafWidth: minLeafWidth)
        let after = minimumWidth(of: split.after, minLeafWidth: minLeafWidth)
        switch split.direction {
        case .horizontal:
            let r = min(max(split.ratio, 0.05), 0.95)
            return max(before / CGFloat(r), after / CGFloat(1 - r))
        case .vertical:
            return max(before, after)
        }
    }

    private static func minimumHeight(of node: KoreViewLayoutNode, minLeafHeight: CGFloat) -> CGFloat {
        guard let split = node.split else { return minLeafHeight }
        let before = minimumHeight(of: split.before, minLeafHeight: minLeafHeight)
        let after = minimumHeight(of: split.after, minLeafHeight: minLeafHeight)
        switch split.direction {
        case .vertical:
            let r = min(max(split.ratio, 0.05), 0.95)
            return max(before / CGFloat(r), after / CGFloat(1 - r))
        case .horizontal:
            return max(before, after)
        }
    }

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
