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

    /// Panes to swipe between in layout order.
    /// When the active session owns multiple blocks, page within that session.
    /// On v2.0 daemons where each block has its own session_id inside one shared host layout tree,
    /// page across the window's placed blocks so horizontal swipe still navigates every split pane.
    private var paneIDs: [String] {
        let currentSession = model.block(activeBlockID)?.sessionID ?? shell.selectedSessionID ?? model.selectedSession
        if let session = currentSession {
            let sessionPanes = model.tabs(in: session)
            if sessionPanes.count > 1 {
                return sessionPanes
            }
        }
        if let windowPanes = model.objectModel?.view.windows.first?.blockIDs,
           windowPanes.count > 1,
           windowPanes.contains(activeBlockID) {
            return windowPanes
        }
        if model.block(activeBlockID) != nil {
            return [activeBlockID]
        }
        return model.blocks.map(\.id)
    }

    private var activeBlock: KoreBlock? {
        model.block(activeBlockID)
    }

    private var viewedBlockSignature: String {
        guard let block = activeBlock else { return "" }
        return "\(block.id)|\(block.updatedAt)|\(block.status)|\(block.agent?.activity ?? "")"
    }

    private var sessionName: String {
        IOSBlockPresentation.sessionSubtitle(
            sessionID: activeBlock?.sessionID ?? shell.selectedSessionID ?? model.selectedSession,
            objectModel: model.objectModel,
            sessions: model.sessionSummaries,
            block: activeBlock,
            fallbackHost: model.host
        )
    }

    var body: some View {
        VStack(spacing: 0) {
            topHeaderBar
                .padding(.horizontal, 16)
                .padding(.top, 4)
                .padding(.bottom, 6)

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
        .onChange(of: model.blocks.map(\.id)) { _, ids in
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
        let state = IOSActivityState(block: activeBlock, pane: model.terminalPanes[activeBlockID])
        let hasUnread = unreadTracker.hasUnreadAttention(
            block: activeBlock,
            pane: model.terminalPanes[activeBlockID],
            isCurrentlyViewed: scenePhase == .active
        )

        return KoreGlassContainer(spacing: 10) {
            HStack(spacing: 12) {
                Button(action: onBack) {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 17, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 40, height: 40)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("back", in: headerNS)
                .contextMenu {
                    Button {
                        onBack()
                    } label: {
                        Label("Sessions", systemImage: "list.bullet")
                    }
                }
                .accessibilityLabel("Back to Sessions")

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

                            if model.effectiveZoomedBlock == activeBlockID {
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

                Menu {
                    Button {
                        Task { await splitPane(direction: "right") }
                    } label: {
                        Label("Split Right", systemImage: "rectangle.split.2x1")
                    }
                    Button {
                        Task { await splitPane(direction: "down") }
                    } label: {
                        Label("Split Down", systemImage: "rectangle.split.1x2")
                    }
                    Button {
                        Task { await model.zoom(block: activeBlockID) }
                    } label: {
                        let zoomed = model.effectiveZoomedBlock == activeBlockID
                        Label(
                            zoomed ? "Unzoom Pane" : "Zoom Pane",
                            systemImage: zoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right"
                        )
                    }
                    Button {
                        Task { await createNewTab() }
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
                        UIPasteboard.general.string = IOSBlockPresentation.koreLink(sessionID: activeBlock?.sessionID, blockID: activeBlockID)
                    } label: {
                        Label("Copy Tab Link", systemImage: "link")
                    }
                    Button {
                        UIPasteboard.general.string = IOSBlockPresentation.koreLink(sessionID: activeBlock?.sessionID)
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
                        Task { await model.closeBlock(activeBlockID) }
                    } label: {
                        Label("Close Pane", systemImage: "xmark")
                    }
                } label: {
                    Image(systemName: "ellipsis")
                        .font(.system(size: 17, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 40, height: 40)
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
        await model.createBlock()
        if let created = model.selectedBlock {
            withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                shell.select(block: created, in: model, focusTerminal: true)
            }
        }
    }
}
#endif
