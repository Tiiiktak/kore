import SwiftUI
import KoreProtocol
#if os(macOS)
import KoreDesign
#endif

@main
struct KoreApp: App {
    @StateObject private var model = WorkspaceModel()
    /// Hidden debug switch: launch with `-KoreMetalDemo YES`. For
    /// connecting at launch see `KoreAutoConnect`.
    private let showMetalDemo = UserDefaults.standard.bool(forKey: "KoreMetalDemo")

    var body: some Scene {
        WindowGroup {
            if showMetalDemo {
                KoreMetalTerminalDemoView()
            } else {
                root
                    .environmentObject(model)
                    .task { await model.autoConnectFromLaunchArguments() }
                    #if DEBUG && os(macOS)
                    .onAppear {
                        KoreInputSelfTest.runIfRequested(model: model)
                        // Debug: `-KoreOpenSettings interface` opens Settings on that tab.
                        if let tab = UserDefaults.standard.string(forKey: "KoreOpenSettings") {
                            KoreSettingsWindowController.shared.show(tab: KoreSettingsTab(rawValue: tab))
                        }
                    }
                    #endif
            }
        }
        #if os(macOS)
        .windowStyle(.hiddenTitleBar)
        .windowToolbarStyle(.unified(showsTitle: false))
        .commands {
            // Rex: Settings… (client.settings, cmd+,), in the app menu.
            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { KoreSettingsWindowController.shared.show() }
                    .keyboardShortcut(",", modifiers: .command)
            }
        }
        #endif
    }

    @ViewBuilder private var root: some View {
        #if os(macOS)
        WorkspaceShellView()
        #else
        WorkspaceView()
        #endif
    }
}
