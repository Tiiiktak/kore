#if os(iOS)
import SwiftUI
import UIKit
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Root iOS/iPadOS shell view.
/// - Compact width (all iPhones including Pro Max in landscape, and iPad Slide Over / narrow Split View):
///   `NavigationStack` from grouped Host → Session → Tab list to full-screen swipeable terminal.
/// - Regular width on iPad (`userInterfaceIdiom == .pad && horizontalSizeClass == .regular`):
///   Collapsible sidebar + multi-pane `KoreWindowLayout` split workspace (or one-pane pager when
///   narrow columns fall below 40 columns) with floating Liquid Glass Title Pill.
struct IOSWorkspaceRootView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var preferences = IOSPreferences.shared
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    @StateObject private var shell = IOSSceneShellState()
    @State private var appliedDebugLaunchScreen = false

    private var useIPadLayout: Bool {
        UIDevice.current.userInterfaceIdiom == .pad && horizontalSizeClass == .regular
    }

    private var theme: KoreTheme {
        colorScheme == .dark ? .koreDark : .merinoLight
    }

    #if DEBUG
    private var debugLaunchScreen: String? {
        UserDefaults.standard.string(forKey: "KoreIOSScreen")
    }
    #endif

    var body: some View {
        Group {
            if useIPadLayout {
                IPadWorkspaceView(
                    shell: shell,
                    onOpenSettings: { shell.openSettings() },
                    onOpenConnect: { shell.openHostsCenter() }
                )
            } else {
                compactNavigationRoot
            }
        }
        .background(
            IOSWindowSceneReader { window in
                shell.attach(window: window)
                IOSWorkspaceActions.shared.register(shell)
            }
        )
        .overlay(alignment: .bottom) {
            IOSKeyRouterHintPill()
                .padding(.bottom, 58)
        }
        .environment(\.koreTheme, theme)
        .environment(\.koreAppearanceStyle, preferences.appearanceStyle)
        .environment(\.koreTerminalFont, preferences.terminalFont(offset: shell.fontSizeOffset))
        .environment(\.koreIOSStickyModifiers, shell.stickyModifiers)
        .preferredColorScheme(preferences.appearance.colorScheme)
        .onAppear {
            _ = IOSKeyboardObserver.shared
            shell.supportsSidebar = useIPadLayout
            IOSWorkspaceActions.shared.install(model: model)
            IOSWorkspaceActions.shared.register(shell)
            IOSAppLifecycleCoordinator.shared.startLaunchConnectIfNeeded(model: model)
            shell.reconcileSelection(in: model)
            applyDebugScreenIfNeeded()
        }
        .onChange(of: useIPadLayout) { wasIPad, isIPad in
            shell.supportsSidebar = isIPad
            if wasIPad && !isIPad {
                // Preserve the active terminal pane when an iPad window shrinks to compact width.
                if model.connected, let active = shell.activeBlockID ?? model.selectedBlock,
                   model.block(active) != nil, shell.navigationPath.isEmpty {
                    shell.activeBlockID = active
                    shell.navigationPath = [active]
                }
            } else if !wasIPad && isIPad {
                if let active = shell.activeBlockID, model.block(active) != nil {
                    shell.select(block: active, in: model, focusTerminal: false)
                }
            }
        }
        .onChange(of: model.allPaneIDs) { _, _ in
            shell.reconcileSelection(in: model)
            if model.connected {
                IOSUnreadTracker.shared.prune(primaryHostID: model.host?.hostID, blocks: model.allPaneIDs.compactMap(model.block))
            }
            applyDebugScreenIfNeeded()
        }
        .onChange(of: model.connected) { _, isConnected in
            if isConnected {
                IOSUnreadTracker.shared.prune(primaryHostID: model.host?.hostID, blocks: model.allPaneIDs.compactMap(model.block))
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: .koreIOSOpenComposer)) { note in
            if let senderScene = note.object as? UIWindowScene,
               let myScene = shell.windowScene,
               senderScene !== myScene {
                return
            }
            withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                shell.showKeyRowBar = true
                shell.composerExpanded = true
            }
        }
        .onOpenURL { url in
            handleOpenURL(url)
        }
        .sheet(isPresented: $shell.showConnectSheet) {
            IOSConnectHostSheet()
                .environment(\.koreInsideGlassSurface, true)
        }
        .sheet(isPresented: $shell.showHostsCenterSheet) {
            HostCommandCenterSheet(initialTab: shell.hostsCenterInitialTab) {
                shell.showHostsCenterSheet = false
            }
            .environment(\.koreInsideGlassSurface, true)
            .environmentObject(model)
        }
        .sheet(item: $shell.shareSheetTarget) { target in
            ShareSessionSheet(
                sessionID: target.sessionID,
                blockID: target.blockID,
                sessionTitle: target.title
            ) {
                shell.shareSheetTarget = nil
            }
            .environment(\.koreInsideGlassSurface, true)
            .environmentObject(model)
        }
        .sheet(isPresented: $shell.showNewTerminalSheet) {
            IOSNewTerminalSheet(
                shell: shell,
                defaultCwd: shell.newTerminalDefaultCwd
            ) { blockID in
                shell.select(block: blockID, in: model, focusTerminal: true)
                if !useIPadLayout {
                    shell.navigationPath = [blockID]
                }
            }
            .environment(\.koreInsideGlassSurface, true)
        }
        .sheet(item: $model.trustPrompt) { prompt in
            IOSTrustPromptSheet(prompt: prompt)
        }
        .sheet(isPresented: $shell.showSettingsSheet, onDismiss: {
            if shell.pendingOpenConnect {
                shell.pendingOpenConnect = false
                shell.showConnectSheet = true
            }
        }) {
            IOSSettingsSheet(onRequestConnect: {
                shell.pendingOpenConnect = true
                shell.showSettingsSheet = false
            })
        }
        .alert("Paste Unsafe Text?", isPresented: Binding(
            get: { model.unsafePaste != nil },
            set: {
                if !$0 {
                    model.unsafePaste = nil
                    shell.pendingEnterAfterUnsafePasteBlockID = nil
                }
            }
        )) {
            Button("Paste", role: .destructive) {
                let pendingBlock = shell.pendingEnterAfterUnsafePasteBlockID
                let pasteBlock = model.unsafePaste?.blockID
                shell.pendingEnterAfterUnsafePasteBlockID = nil
                model.confirmUnsafePaste()
                if let pendingBlock, pendingBlock == pasteBlock {
                    model.sendTerminalKey(blockID: pendingBlock, KoreKeyEvent(key: .enter))
                }
            }
            Button("Cancel", role: .cancel) {
                model.unsafePaste = nil
                shell.pendingEnterAfterUnsafePasteBlockID = nil
            }
        } message: {
            Text("This paste could run commands before you can review them. Paste it anyway?")
        }
    }

    @ViewBuilder
    private var compactNavigationRoot: some View {
        if !model.connected {
            IOSWebGlassConnectScreen()
        } else {
            NavigationStack(path: $shell.navigationPath) {
                IOSWebGlassHomeView(
                    shell: shell,
                    onSelectBlock: { blockID in
                        shell.select(block: blockID, in: model, focusTerminal: false)
                        shell.navigationPath = [blockID]
                    },
                    onOpenSettings: { shell.openSettings() },
                    onOpenConnect: { shell.openHostsCenter() }
                )
                .toolbar(.hidden, for: .navigationBar)
                .overlay(alignment: .bottom) {
                    if let undoBanner = model.undoBanner {
                        IOSUndoCloseBanner(banner: undoBanner)
                            .padding(.bottom, 64)
                            .transition(.move(edge: .bottom).combined(with: .opacity))
                    }
                }
                .animation(.spring(response: 0.28, dampingFraction: 0.86), value: model.undoBanner)
                .navigationDestination(for: String.self) { blockID in
                    IOSFullScreenTerminalView(shell: shell, initialBlockID: blockID) {
                        shell.composerExpanded = false
                        shell.isComposerFocused = false
                        shell.showMobileDrawer = false
                        shell.navigationPath.removeAll()
                    }
                }
            }
        }
    }

    private func handleOpenURL(_ url: URL) {
        guard url.scheme?.lowercased() == "kore" else { return }
        if url.host?.lowercased() == "pair" {
            let raw = url.absoluteString
            Task {
                do {
                    let host = try await IOSHostStore.shared.pair(
                        input: raw, address: nil, fingerprint: nil, label: nil
                    )
                    IOSAppLifecycleCoordinator.shared.markUserConnecting()
                    await IOSHostStore.shared.connect(model, to: host)
                } catch {
                    model.error = "Couldn’t pair: \(error.localizedDescription)"
                    shell.showConnectSheet = true
                }
            }
            return
        }
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return }
        let queryItems = components.queryItems ?? []
        let blockParam = queryItems.first(where: { $0.name == "block" })?.value
        var sessionParam = queryItems.first(where: { $0.name == "session" })?.value
        if sessionParam == nil, components.host?.lowercased() == "session" {
            let trimmed = components.path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            if !trimmed.isEmpty { sessionParam = trimmed }
        }

        if let blockID = blockParam, model.block(blockID) != nil {
            shell.select(block: blockID, in: model, focusTerminal: true)
            if !useIPadLayout {
                shell.navigationPath = [blockID]
            }
        } else if let sessionID = sessionParam, model.sessions.contains(sessionID) {
            shell.selectedSessionID = sessionID
            if let first = model.tabs(in: sessionID).first.flatMap(model.representativeBlock(of:)) {
                shell.select(block: first, in: model, focusTerminal: true)
                if !useIPadLayout {
                    shell.navigationPath = [first]
                }
            }
        }
    }

    private func applyDebugScreenIfNeeded() {
        #if DEBUG
        guard !appliedDebugLaunchScreen, let screen = debugLaunchScreen else { return }
        switch screen {
        case "terminal", "keyRow":
            if let first = shell.activeBlockID ?? model.selectedBlock ?? model.allPaneIDs.first {
                appliedDebugLaunchScreen = true
                shell.select(block: first, in: model, focusTerminal: false)
                if screen == "keyRow" {
                    shell.showKeyRowBar = true
                }
                if !useIPadLayout {
                    shell.navigationPath = [first]
                }
            }
        case "connect":
            appliedDebugLaunchScreen = true
            shell.showConnectSheet = true
        case "settings":
            appliedDebugLaunchScreen = true
            shell.showSettingsSheet = true
        default:
            appliedDebugLaunchScreen = true
        }
        #endif
    }
}
#endif
