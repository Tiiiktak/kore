import SwiftUI
import KoreDesign
import KoreProtocol
#if os(macOS)
import KoreWorkbench
#endif

@main
struct KoreApp: App {
    @StateObject private var model = WorkspaceModel()
    @State private var localization = KoreLocalizationStore.shared
    #if os(macOS)
    @ObservedObject private var actions = WorkspaceActions.shared
    @Environment(\.openWindow) private var openWindow
    #endif
    /// Hidden debug switch: launch with `-KoreMetalDemo YES`. For
    /// connecting at launch see `KoreAutoConnect`.
    private let showMetalDemo = UserDefaults.standard.bool(forKey: "KoreMetalDemo")

    #if os(macOS)
    init() {
        // Before the first window: Rex has no window tabs (no Show Tab
        // Bar, Show All Tabs or Merge All Windows).
        MenuBarFixups.shared.install()
    }
    #endif

    var body: some Scene {
        WindowGroup(id: "workspace") {
            if showMetalDemo {
                KoreMetalTerminalDemoView()
            } else {
                root
                    .environmentObject(model)
                    .environment(\.locale, localization.effectiveLocale)
                    .task { await model.autoConnectFromLaunchArguments() }
                    #if os(macOS)
                    .onAppear {
                        actions.install(model: model)
                        actions.openWindow = { openWindow(id: "workspace") }
                    }
                    .onOpenURL { url in
                        Task { await model.handleIncomingURL(url) }
                    }
                    #endif
                    #if DEBUG && os(macOS)
                    .onAppear {
                        KoreInputSelfTest.runIfRequested(model: model)
                        KoreKeyDrill.runIfRequested(model: model)
                        KoreHitDiagnostics.installIfRequested()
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
        .commands { WorkspaceCommands(actions: actions, model: model, settings: KoreSettingsWindowController.shared.store) }
        #elseif os(iOS)
        .commands { IOSWorkspaceCommands(actions: IOSWorkspaceActions.shared, model: model) }
        #endif
    }

    @ViewBuilder private var root: some View {
        #if os(macOS)
        WorkspaceShellView()
        #else
        IOSWorkspaceRootView()
        #endif
    }
}
