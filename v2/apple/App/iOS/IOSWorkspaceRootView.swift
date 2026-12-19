#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Root iOS/iPadOS shell view.
/// Step 1 implements the iPhone grouped Host → Session → Tab list with Liquid Glass dock.
/// Subsequent steps add the full-screen swipeable terminal, software key row, and iPad split layout.
struct IOSWorkspaceRootView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.colorScheme) private var colorScheme

    @State private var navigationPath: [String] = []
    @State private var showConnectSheet = false
    @State private var showSettingsSheet = false

    private var theme: KoreTheme {
        colorScheme == .dark ? .koreDark : .merinoLight
    }

    var body: some View {
        NavigationStack(path: $navigationPath) {
            IOSSessionsListView(
                style: .iphoneCard,
                onSelectBlock: { blockID in
                    navigationPath = [blockID]
                },
                onOpenSettings: { showSettingsSheet = true },
                onOpenConnect: { showConnectSheet = true }
            )
            .toolbar(.hidden, for: .navigationBar)
            .navigationDestination(for: String.self) { blockID in
                IOSFullScreenTerminalView(initialBlockID: blockID) {
                    navigationPath.removeAll()
                }
            }
        }
        .environment(\.koreTheme, theme)
        .onAppear {
            IOSWorkspaceActions.shared.install(model: model)
            IOSWorkspaceActions.shared.openSettings = { showSettingsSheet = true }
            IOSWorkspaceActions.shared.openConnect = { showConnectSheet = true }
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
}
#endif
