import SwiftUI
import KoreProtocol
#if os(macOS)
import KoreDesign
import KoreWorkbench
#endif

@main
struct KoreApp: App {
    @StateObject private var model = WorkspaceModel()
    #if os(macOS)
    @ObservedObject private var actions = WorkspaceActions.shared
    @Environment(\.openWindow) private var openWindow
    #endif
    /// Hidden debug switch: launch with `-KoreMetalDemo YES`. For
    /// connecting at launch see `KoreAutoConnect`.
    private let showMetalDemo = UserDefaults.standard.bool(forKey: "KoreMetalDemo")

    var body: some Scene {
        WindowGroup(id: "workspace") {
            if showMetalDemo {
                KoreMetalTerminalDemoView()
            } else {
                root
                    .environmentObject(model)
                    .task { await model.autoConnectFromLaunchArguments() }
                    #if os(macOS)
                    .onAppear {
                        actions.install(model: model)
                        actions.openWindow = { openWindow(id: "workspace") }
                    }
                    #endif
                    #if DEBUG && os(macOS)
                    .onAppear {
                        KoreInputSelfTest.runIfRequested(model: model)
                        KoreKeyDrill.runIfRequested(model: model)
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
        .commands { WorkspaceCommands(actions: actions, model: model) }
        #elseif os(iOS)
        .commands { IOSWorkspaceCommands(actions: IOSWorkspaceActions.shared, model: model) }
        #endif
    }

    @ViewBuilder private var root: some View {
        #if os(macOS)
        WorkspaceShellView()
        #elseif os(iOS)
        IOSWorkspaceRootView()
        #else
        WorkspaceView()
        #endif
    }
}
