#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Full-screen iPhone terminal matching rex-ios-ui-spec §2.3 / S3:
/// - Top floating header bar: circular dark Liquid Glass Back button (tap pops, long-press shows
///   "Sessions" history), active tab icon + title + `~/cwd` + session subtitle, circular dark
///   Liquid Glass `...` menu (split, zoom, new tab, copy link, close).
/// - Horizontal paged swipe between panes (`TabView(.page)`) without mutating desktop layout,
///   with bottom safe area respected so bottom rows stay visible above the dock and home indicator,
///   and PTY size reported ONLY for the currently visible pane.
/// - Bottom floating dark Liquid Glass Pane-Switcher Dock, Key Row, or expandable Composer Bar.
struct IOSFullScreenTerminalView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @ObservedObject private var keyboardObserver = IOSKeyboardObserver.shared
    @ObservedObject private var unreadTracker = IOSUnreadTracker.shared
    @Environment(\.scenePhase) private var scenePhase
    @Namespace private var headerNS

    let initialBlockID: String
    let onBack: () -> Void

    private var activeBlockID: String {
        shell.activeBlockID ?? initialBlockID
    }

    private var activeBlockBinding: Binding<String> {
        Binding(
            get: { shell.activeBlockID ?? initialBlockID },
            set: { newValue in
                if shell.activeBlockID != newValue {
                    shell.select(block: newValue, in: model, focusTerminal: true)
                }
            }
        )
    }

    /// Panes to swipe between: every pane of the tab (window) that places the
    /// active pane, in layout order, every layer. Paging never changes the
    /// shared layout; it only moves this phone's focus.
    private var paneIDs: [String] {
        let panes = model.panes(inWindowOf: activeBlockID)
        if !panes.isEmpty { return panes }
        return model.block(activeBlockID) != nil ? [activeBlockID] : []
    }

    private var activeBlock: KorePaneInfo? {
        model.block(activeBlockID)
    }

    private var viewedBlockSignature: String {
        guard let block = activeBlock else { return "" }
        return "\(block.id)|\(block.title)|\(block.activity ?? "")"
    }

    private var zoomedBlockID: String? { model.zoomedBlock(inWindowOf: activeBlockID) }

    private var sessionName: String {
        IOSBlockPresentation.sessionTitle(activeBlock?.sessionID ?? shell.selectedSessionID ?? model.selectedSession, model: model)
    }

    private var hasOtherAlert: (waiting: Bool, done: Bool) {
        var waiting = false
        var done = false
        for bid in model.allPaneIDs where bid != activeBlockID {
            let st = IOSActivityState(block: model.block(bid), pane: model.livePanes.paneState(for: bid))
            if st == .blocked || st == .error { waiting = true }
            else if st == .done { done = true }
        }
        return (waiting, done)
    }

    var body: some View {
        ZStack(alignment: .leading) {
            VStack(spacing: 0) {
                topHeaderBar
                    .padding(.horizontal, 12)
                    .padding(.top, 4)
                    .padding(.bottom, 6)

                if shell.findBarBlockID == activeBlockID {
                    IOSInlineFindBar(shell: shell)
                        .padding(.horizontal, 12)
                        .padding(.bottom, 6)
                        .transition(.move(edge: .top).combined(with: .opacity))
                }

                if let error = model.error {
                    HStack(spacing: 8) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .foregroundStyle(.orange)
                        Text(error)
                            .font(.caption)
                            .lineLimit(1)
                        Spacer()
                        Button { model.error = nil } label: {
                            Image(systemName: "xmark")
                                .font(.caption.weight(.semibold))
                        }
                        .buttonStyle(.plain)
                    }
                    .foregroundStyle(.white)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                    .background(.orange.opacity(0.20))
                }

                IOSConnectionStatusBanner()
                    .padding(.horizontal, 12)
                    .padding(.bottom, 4)

                panePager
            }
            .overlay(alignment: .bottom) {
                if let undoBanner = model.undoBanner {
                    IOSUndoCloseBanner(banner: undoBanner)
                        .padding(.bottom, 14)
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                }
            }
            .animation(.spring(response: 0.28, dampingFraction: 0.86), value: model.undoBanner)

            // Slide-over Liquid Glass Navigation Drawer
            if shell.showMobileDrawer {
                Color.black.opacity(0.42)
                    .ignoresSafeArea()
                    .onTapGesture {
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                            shell.showMobileDrawer = false
                        }
                    }
                    .transition(.opacity)

                IOSWebGlassSidebarView(
                    shell: shell,
                    selectedBlockID: activeBlockID,
                    isDrawer: true,
                    onSelectBlock: { bid in
                        shell.select(block: bid, in: model, focusTerminal: true)
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                            shell.showMobileDrawer = false
                        }
                    },
                    onOpenSettings: {
                        shell.showMobileDrawer = false
                        shell.openSettings()
                    },
                    onOpenConnect: {
                        shell.showMobileDrawer = false
                        shell.openConnect()
                    },
                    onCollapse: {
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                            shell.showMobileDrawer = false
                        }
                    }
                )
                .frame(width: 288)
                .clipShape(RoundedRectangle(cornerRadius: 24, style: .continuous))
                .padding(.vertical, 8)
                .padding(.leading, 8)
                .shadow(color: .black.opacity(0.35), radius: 24, x: 8)
                .transition(.move(edge: .leading))
            }
        }
        .animation(.spring(response: 0.28, dampingFraction: 0.88), value: shell.showMobileDrawer)
        .background(IOSBlockPresentation.terminalSurfaceColor.ignoresSafeArea())
        .environment(\.colorScheme, .dark)
        .toolbar(.hidden, for: .navigationBar)
        .koreSafeAreaBar(edge: .bottom) {
            if shell.composerExpanded && !paneIDs.isEmpty {
                IOSComposerBar(
                    onSubmitPaste: { payload in
                        shell.submitComposerPaste(payload, blockID: activeBlockID, model: model)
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
            } else if !keyboardObserver.isVisible && !paneIDs.isEmpty {
                if shell.showKeyRowBar {
                    IOSKeyboardKeyRowBar(
                        sticky: shell.stickyModifiers,
                        composerExpanded: $shell.composerExpanded,
                        onKey: { event in
                            model.sendTerminalKey(blockID: activeBlockID, event)
                        },
                        onPaste: {
                            if let pasted = UIPasteboard.general.string {
                                model.sendTerminalPaste(blockID: activeBlockID, pasted)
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
                        activeBlockID: activeBlockID,
                        isBusy: model.busy,
                        onSelectPane: { id in
                            shell.select(block: id, in: model, focusTerminal: true)
                        },
                        onAddPane: {
                            Task { await splitPane(direction: "right") }
                        },
                        onShowKeyRow: {
                            withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                                shell.showKeyRowBar = true
                            }
                        }
                    )
                    .padding(.bottom, 12)
                }
            }
        }
        .onAppear {
            if shell.activeBlockID == nil {
                shell.select(block: initialBlockID, in: model, focusTerminal: true)
            } else {
                markActiveBlockViewedIfActive()
            }
        }
        .onChange(of: viewedBlockSignature) { _, _ in
            markActiveBlockViewedIfActive()
        }
        .onChange(of: scenePhase) { _, newPhase in
            if newPhase == .active {
                markActiveBlockViewedIfActive()
            }
        }
        .onChange(of: model.allPaneIDs) { _, ids in
            guard !ids.contains(activeBlockID) else { return }
            if let fallback = model.selectedBlock, ids.contains(fallback) {
                shell.select(block: fallback, in: model, focusTerminal: false)
            } else if let first = ids.first {
                shell.select(block: first, in: model, focusTerminal: false)
            } else {
                onBack()
            }
        }
    }

    private func markActiveBlockViewedIfActive() {
        guard scenePhase == .active, let block = activeBlock else { return }
        unreadTracker.markViewed(block: block)
    }

    // MARK: - Top Floating Header Bar (Spec §2.3 / S3)

    private var topHeaderBar: some View {
        let title = IOSBlockPresentation.displayTitle(activeBlock, fallback: activeBlockID)
        let cwd = IOSBlockPresentation.abbreviatedCwd(activeBlock)
        let kind = IOSProgramKind(block: activeBlock)
        let state = IOSActivityState(block: activeBlock, pane: model.livePanes.paneState(for: activeBlockID))
        let hasUnread = unreadTracker.hasUnreadAttention(
            block: activeBlock,
            pane: model.livePanes.paneState(for: activeBlockID),
            isCurrentlyViewed: scenePhase == .active
        )

        let alertInfo = hasOtherAlert
        let isFloating = activeBlock?.layerKind == .floating
        return KoreGlassContainer(spacing: 8) {
            HStack(spacing: 8) {
                Button {
                    withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                        shell.showMobileDrawer.toggle()
                    }
                } label: {
                    ZStack(alignment: .topTrailing) {
                        Image(systemName: "sidebar.left")
                            .font(.system(size: 16, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(width: 38, height: 38)
                            .contentShape(Circle())
                        if alertInfo.waiting || alertInfo.done {
                            Circle()
                                .fill(alertInfo.waiting ? Color.orange : Color.green)
                                .frame(width: 8, height: 8)
                                .offset(x: -5, y: 6)
                        }
                    }
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("drawer", in: headerNS)
                .contextMenu {
                    Button {
                        onBack()
                    } label: {
                        Label(ShellL10n.tr("ios.terminal.back_home"), systemImage: "house")
                    }
                }
                .accessibilityLabel("Open Navigation Drawer")

                Button(action: onBack) {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 34, height: 38)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("back", in: headerNS)
                .accessibilityLabel("Back to Home")

                // Center title cluster matching S3 (icon + bold title + dim cwd + session subtitle).
                HStack(spacing: 10) {
                    IOSTabIconView(
                        kind: kind,
                        paneCount: paneIDs.count,
                        size: 28,
                        cornerRadius: 7,
                        agentFocusStyle: false,
                        orientation: .vertical,
                        hasUnreadDot: hasUnread,
                        haloColor: IOSBlockPresentation.terminalSurfaceColor
                    )

                    VStack(alignment: .leading, spacing: 1) {
                        HStack(spacing: 4) {
                            Group {
                                if let cwd {
                                    Text("\(Text(title).font(.system(size: 15, weight: .semibold)).foregroundStyle(.white)) \(Text(cwd).font(.system(size: 14, weight: .regular)).foregroundStyle(Color(koreHex: 0x6E737D)))")
                                } else {
                                    Text(title)
                                        .font(.system(size: 15, weight: .semibold))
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

                        HStack(spacing: 6) {
                            Text(sessionName)
                                .font(.system(size: 12, weight: .regular))
                                .foregroundStyle(Color(koreHex: 0x6E737D))
                                .lineLimit(1)

                            if zoomedBlockID == activeBlockID {
                                Text("Zoomed")
                                    .font(.system(size: 10, weight: .semibold))
                                    .foregroundStyle(.white.opacity(0.85))
                                    .padding(.horizontal, 5)
                                    .padding(.vertical, 1)
                                    .background(Color.white.opacity(0.16), in: Capsule())
                            }
                        }
                    }

                    Spacer(minLength: 0)
                }
                .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)

                Button {
                    withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                        if shell.findBarBlockID == activeBlockID {
                            shell.closeFind()
                        } else {
                            shell.openFind(for: activeBlockID, in: model)
                        }
                    }
                } label: {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(shell.findBarBlockID == activeBlockID ? Color(koreHex: KorePalette.accent) : .white)
                        .frame(width: 38, height: 38)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(
                    shell.findBarBlockID == activeBlockID ? .tinted(Color.accentColor.opacity(0.25), interactive: true) : .interactive(),
                    in: .circle
                )
                .koreGlassID("find", in: headerNS)
                .accessibilityLabel("Find in Terminal")

                Menu {
                    Button {
                        Task { await splitPane(direction: "right") }
                    } label: {
                        Label(ShellL10n.tr("panel.context.split_right"), systemImage: "rectangle.split.2x1")
                    }
                    Button {
                        Task { await splitPane(direction: "down") }
                    } label: {
                        Label(ShellL10n.tr("panel.context.split_down"), systemImage: "rectangle.split.1x2")
                    }
                    Button {
                        Task { await model.toggleFloat(block: activeBlockID) }
                    } label: {
                        Label(
                            isFloating ? ShellL10n.tr("panel.context.dock") : ShellL10n.tr("panel.context.float"),
                            systemImage: isFloating ? "rectangle.inset.filled" : "macwindow.on.rectangle"
                        )
                    }
                    .disabled(!isFloating && paneIDs.count < 2)
                    Button {
                        Task { await model.newFloatingLayer() }
                    } label: {
                        Label(ShellL10n.tr("pane.new_floating"), systemImage: "plus.rectangle.on.rectangle")
                    }
                    Button {
                        Task { await model.zoom(block: activeBlockID) }
                    } label: {
                        let zoomed = zoomedBlockID == activeBlockID
                        Label(
                            zoomed ? ShellL10n.tr("panel.context.restore") : ShellL10n.tr("panel.context.zoom"),
                            systemImage: zoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right"
                        )
                    }
                    Button {
                        shell.newTerminalDefaultCwd = activeBlock?.cwd
                        shell.showNewTerminalSheet = true
                    } label: {
                        Label(ShellL10n.tr("ios.terminal.new_agent"), systemImage: "plus.square")
                    }
                    Button {
                        withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                            shell.composerExpanded.toggle()
                        }
                    } label: {
                        Label(shell.composerExpanded ? ShellL10n.tr("ios.terminal.hide_composer") : ShellL10n.tr("ios.terminal.show_composer"), systemImage: "text.bubble")
                    }

                    Divider()

                    Button {
                        shell.openSettings()
                    } label: {
                        Label(ShellL10n.tr("sidebar.footer.settings"), systemImage: "gearshape")
                    }
                    Button {
                        UIPasteboard.general.string = IOSBlockPresentation.koreLink(sessionID: activeBlock?.sessionID, blockID: activeBlockID)
                    } label: {
                        Label(ShellL10n.tr("ipad.copy_tab_link"), systemImage: "link")
                    }
                    Button {
                        Task { await model.refresh() }
                    } label: {
                        Label(ShellL10n.tr("common.refresh"), systemImage: "arrow.clockwise")
                    }

                    Divider()

                    Button(role: .destructive) {
                        Task { await model.closeBlock(activeBlockID) }
                    } label: {
                        Label(ShellL10n.tr("panel.context.close"), systemImage: "xmark")
                    }
                } label: {
                    Image(systemName: "ellipsis")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 38, height: 38)
                        .contentShape(Circle())
                }
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("more", in: headerNS)
                .accessibilityLabel("Pane Menu")
            }
            .frame(height: 44)
        }
    }

    // MARK: - Swipeable Paged Terminal Viewport (Spec §2.3 / ios.terminal.swipe_between_panes)

    private var panePager: some View {
        TabView(selection: activeBlockBinding) {
            ForEach(paneIDs, id: \.self) { id in
                terminalPane(for: id)
                    .tag(id)
            }
        }
        .tabViewStyle(.page(indexDisplayMode: .never))
    }

    @ViewBuilder
    private func terminalPane(for id: String) -> some View {
        let isVisible = (id == activeBlockID)
        let info = model.block(id)
        switch info?.panelKind ?? .terminal {
        case .terminal:
            IOSTerminalPaneView(
                id: id,
                isActive: isVisible,
                stickyModifiers: shell.stickyModifiers,
                reportsSize: isVisible,
                minimumColsToReport: 20,
                onActivate: {
                    shell.select(block: id, in: model, focusTerminal: false)
                }
            )
            .padding(.horizontal, 6)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(IOSBlockPresentation.terminalSurfaceColor)
        case .file:
            RemoteFilesView(
                initialPath: info?.panelFilePath ?? "~",
                embeddedInPane: true,
                onOpenTerminalAtPath: { path in
                    Task {
                        if await model.launchTerminal(cwd: path), let bid = model.selectedBlock {
                            shell.select(block: bid, in: model, focusTerminal: true)
                        }
                    }
                },
                onPathChanged: { newPath in
                    Task { await model.updateBlockConfig(id, config: ["path": .string(newPath)]) }
                }
            )
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        case .browser:
            EmbeddedBrowserView(
                initialURL: info?.panelBrowserURL ?? "",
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

    // MARK: - Actions

    private func splitPane(direction: String) async {
        await model.split(block: activeBlockID, direction: direction)
        if let created = model.selectedBlock {
            withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                shell.select(block: created, in: model, focusTerminal: true)
            }
        }
    }

    private func createNewTab() async {
        await model.newTab(besideBlock: activeBlockID)
        if let created = model.selectedBlock {
            withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                shell.select(block: created, in: model, focusTerminal: true)
            }
        }
    }
}
#endif
