import SwiftUI
import KoreProtocol

@main
struct KoreApp: App {
    @StateObject private var model = WorkspaceModel()
    /// Hidden debug switch: launch with `-KoreMetalDemo YES`.
    private let showMetalDemo = UserDefaults.standard.bool(forKey: "KoreMetalDemo")

    var body: some Scene {
        WindowGroup {
            if showMetalDemo {
                KoreMetalTerminalDemoView()
            } else {
                WorkspaceView().environmentObject(model)
            }
        }
    }
}
