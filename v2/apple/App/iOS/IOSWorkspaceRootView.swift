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
                IOSBlockPlaceholderTerminalView(blockID: blockID)
            }
        }
        .environment(\.koreTheme, theme)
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

/// Minimal terminal destination for Step 1 (replaced by the full-screen swipeable terminal in Step 2).
private struct IOSBlockPlaceholderTerminalView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let blockID: String

    var body: some View {
        Group {
            if KoreTerminalStreamController.usesEngine {
                TerminalMetalPaneView(id: blockID)
            } else {
                TerminalViewportView(
                    pane: model.terminalPane(for: blockID),
                    isActive: model.selectedBlock == blockID,
                    onInput: { bytes in model.sendTerminalInput(blockID: blockID, bytes: bytes) },
                    onResize: { cols, rows in model.reportTerminalSize(blockID: blockID, cols: cols, rows: rows) },
                    onLoadScrollback: { model.loadScrollback(blockID: blockID) }
                )
            }
        }
        .background(Color(koreHex: KorePalette.terminalDark).ignoresSafeArea())
        .navigationTitle(IOSBlockPresentation.displayTitle(model.block(blockID), fallback: blockID))
        .navigationBarTitleDisplayMode(.inline)
        .onAppear { model.select(block: blockID) }
    }
}
#endif
