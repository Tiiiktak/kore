#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Root iOS/iPadOS shell view.
/// - Compact width (iPhone / Slide Over): `NavigationStack` from grouped Host → Session → Tab list
///   to full-screen swipeable terminal with Liquid Glass header, Pane-Switcher Dock, and key row.
/// - Regular width (iPad / Stage Manager): Collapsible sidebar + multi-pane `KoreWindowLayout`
///   split workspace with floating Liquid Glass Title Pill.
struct IOSWorkspaceRootView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    @State private var navigationPath: [String] = []
    @State private var showConnectSheet = false
    @State private var showSettingsSheet = false
    @State private var appliedDebugLaunchScreen = false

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
            if horizontalSizeClass == .regular {
                IPadWorkspaceView(
                    onOpenSettings: { showSettingsSheet = true },
                    onOpenConnect: { showConnectSheet = true }
                )
            } else {
                compactNavigationRoot
            }
        }
        .environment(\.koreTheme, theme)
        .onAppear {
            IOSWorkspaceActions.shared.install(model: model)
            IOSWorkspaceActions.shared.openSettings = { showSettingsSheet = true }
            IOSWorkspaceActions.shared.openConnect = { showConnectSheet = true }
            applyDebugScreenIfNeeded()
        }
        .onChange(of: model.blocks.map(\.id)) { _, _ in
            applyDebugScreenIfNeeded()
        }
        .sheet(isPresented: $showConnectSheet) {
            IOSConnectHostSheet()
        }
        .sheet(isPresented: $showSettingsSheet) {
            IOSSettingsSheet(onOpenConnect: { showConnectSheet = true })
        }
        .alert("Paste Unsafe Text?", isPresented: Binding(
            get: { model.unsafePaste != nil },
            set: { if !$0 { model.unsafePaste = nil } }
        )) {
            Button("Paste", role: .destructive) { model.confirmUnsafePaste() }
            Button("Cancel", role: .cancel) { model.unsafePaste = nil }
        } message: {
            Text("This paste could run commands before you can review them. Paste it anyway?")
        }
    }

    private var compactNavigationRoot: some View {
        let startAgentFocus: Bool
        let startKeyRow: Bool
        #if DEBUG
        startAgentFocus = debugLaunchScreen == "agentFocus"
        startKeyRow = debugLaunchScreen == "keyRow"
        #else
        startAgentFocus = false
        startKeyRow = false
        #endif

        return NavigationStack(path: $navigationPath) {
            IOSSessionsListView(
                style: .iphoneCard,
                initialAgentFocus: startAgentFocus,
                onSelectBlock: { blockID in
                    navigationPath = [blockID]
                },
                onOpenSettings: { showSettingsSheet = true },
                onOpenConnect: { showConnectSheet = true }
            )
            .toolbar(.hidden, for: .navigationBar)
            .navigationDestination(for: String.self) { blockID in
                IOSFullScreenTerminalView(initialBlockID: blockID, initialKeyRowVisible: startKeyRow) {
                    navigationPath.removeAll()
                }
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
                if horizontalSizeClass != .regular {
                    navigationPath = [first]
                }
            }
        case "connect":
            appliedDebugLaunchScreen = true
            showConnectSheet = true
        case "settings":
            appliedDebugLaunchScreen = true
            showSettingsSheet = true
        default:
            appliedDebugLaunchScreen = true
        }
        #endif
    }
}
#endif
