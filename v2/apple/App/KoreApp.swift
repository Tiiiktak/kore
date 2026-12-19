import SwiftUI
import KoreProtocol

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
                    .onAppear { KoreInputSelfTest.runIfRequested(model: model) }
                    #endif
            }
        }
        #if os(macOS)
        .windowStyle(.hiddenTitleBar)
        .windowToolbarStyle(.unified(showsTitle: false))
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
