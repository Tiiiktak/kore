import SwiftUI
import KoreProtocol

@main
struct KoreApp: App {
    @StateObject private var model = WorkspaceModel()
    var body: some Scene {
        WindowGroup { WorkspaceView().environmentObject(model) }
    }
}
