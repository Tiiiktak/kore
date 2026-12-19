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
///   Collapsible sidebar + multi-pane `KoreWindowLayout` split workspace with floating Liquid Glass Title Pill.
struct IOSWorkspaceRootView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var preferences = IOSPreferences.shared
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @Environment(\.scenePhase) private var scenePhase

    @StateObject private var shell = IOSSceneShellState()
    @State private var appliedDebugLaunchScreen = false
    @State private var attemptedKeychainConnect = false
    @State private var wasBackgrounded = false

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
                    onOpenConnect: { shell.openConnect() }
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
        .environment(\.koreTerminalFont, preferences.terminalFont(offset: shell.fontSizeOffset))
        .preferredColorScheme(preferences.appearance.colorScheme)
        .onAppear {
            _ = IOSKeyboardObserver.shared
            shell.supportsSidebar = useIPadLayout
            IOSWorkspaceActions.shared.install(model: model)
            IOSWorkspaceActions.shared.register(shell)
            applyDebugScreenIfNeeded()
        }
        .task {
            await connectFromKeychainIfNeeded()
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
                if let active = shell.activeBlockID, model.block(active) != nil, model.selectedBlock != active {
                    model.select(block: active)
                }
            }
        }
        .onChange(of: scenePhase) { _, newPhase in
            switch newPhase {
            case .background:
                wasBackgrounded = true
            case .active:
                let needsStreamRecovery: Bool
                switch model.terminalState {
                case .failed, .reconnecting:
                    needsStreamRecovery = true
                default:
                    needsStreamRecovery = false
                }
                if model.connected && (wasBackgrounded || needsStreamRecovery) {
                    model.reconnectTerminal()
                    Task { await model.refresh() }
                }
                wasBackgrounded = false
            default:
                break
            }
        }
        .onChange(of: model.blocks.map(\.id)) { _, _ in
            applyDebugScreenIfNeeded()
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

    private var compactNavigationRoot: some View {
        let startAgentFocus: Bool
        #if DEBUG
        startAgentFocus = debugLaunchScreen == "agentFocus"
        #else
        startAgentFocus = false
        #endif

        return NavigationStack(path: $shell.navigationPath) {
            IOSSessionsListView(
                style: .iphoneCard,
                initialAgentFocus: startAgentFocus,
                onSelectBlock: { blockID in
                    shell.activeBlockID = blockID
                    shell.navigationPath = [blockID]
                },
                onOpenSettings: { shell.openSettings() },
                onOpenConnect: { shell.openConnect() }
            )
            .toolbar(.hidden, for: .navigationBar)
            .navigationDestination(for: String.self) { blockID in
                IOSFullScreenTerminalView(shell: shell, initialBlockID: blockID) {
                    shell.composerExpanded = false
                    shell.navigationPath.removeAll()
                }
            }
        }
    }

    private func connectFromKeychainIfNeeded() async {
        guard !attemptedKeychainConnect else { return }
        attemptedKeychainConnect = true
        // Let launch-argument auto-connect win when provided (e.g. E2E / simulator harness).
        if KoreAutoConnect.parse(arguments: ProcessInfo.processInfo.arguments) != nil {
            return
        }
        guard !model.connected, !model.busy, let saved = IOSConnectionKeychain.load() else { return }
        model.address = saved.url
        model.token = saved.token
        await model.connect()
    }

    private func handleOpenURL(_ url: URL) {
        guard url.scheme?.lowercased() == "kore" else { return }
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return }
        let queryItems = components.queryItems ?? []
        let blockParam = queryItems.first(where: { $0.name == "block" })?.value
        var sessionParam = queryItems.first(where: { $0.name == "session" })?.value
        if sessionParam == nil, components.host?.lowercased() == "session" {
            let trimmed = components.path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            if !trimmed.isEmpty { sessionParam = trimmed }
        }

        if let blockID = blockParam, let block = model.block(blockID) {
            if block.sessionID != model.selectedSession {
                model.select(session: block.sessionID)
            }
            model.select(block: blockID)
            shell.activeBlockID = blockID
            IOSUnreadTracker.shared.markViewed(block: block)
            if !useIPadLayout {
                shell.navigationPath = [blockID]
            }
            IOSTerminalFocusCoordinator.shared.requestFocusOnActivePane(in: shell.window)
        } else if let sessionID = sessionParam, model.sessions.contains(sessionID) {
            model.select(session: sessionID)
            if let first = model.tabs(in: sessionID).first {
                model.select(block: first)
                shell.activeBlockID = first
                if let block = model.block(first) {
                    IOSUnreadTracker.shared.markViewed(block: block)
                }
                if !useIPadLayout {
                    shell.navigationPath = [first]
                }
                IOSTerminalFocusCoordinator.shared.requestFocusOnActivePane(in: shell.window)
            }
        }
    }

    private func applyDebugScreenIfNeeded() {
        #if DEBUG
        guard !appliedDebugLaunchScreen, let screen = debugLaunchScreen else { return }
        switch screen {
        case "terminal", "keyRow":
            if let first = model.selectedBlock ?? model.blocks.first?.id {
                appliedDebugLaunchScreen = true
                shell.activeBlockID = first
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
