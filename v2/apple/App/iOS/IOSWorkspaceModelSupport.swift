#if os(iOS)
import Foundation
import KoreProtocol

/// The v2.1 object model as the iOS shell reads it. Rex's iOS list is
/// Host → Session → Tab, where a tab is one window of a session (the same
/// `KoreTabRef` the Mac sidebar uses), and the full-screen terminal pages
/// between the panes of that window. Nothing here keeps state: every value
/// comes from `WorkspaceModel.views`, the `session.view` of each session.
extension WorkspaceModel {
    /// The window that places `blockID`.
    func windowView(containing blockID: String?) -> KoreWindowView? {
        guard let blockID, let info = block(blockID) else { return nil }
        return window(KoreTabRef(sessionID: info.sessionID, windowID: info.windowID))
    }

    /// The tab that places `blockID`.
    func tab(containing blockID: String?) -> KoreTabRef? {
        guard let blockID, let info = block(blockID) else { return nil }
        return KoreTabRef(sessionID: info.sessionID, windowID: info.windowID)
    }

    /// The panes of the window that places `blockID`, in layout order.
    func panes(inWindowOf blockID: String?) -> [String] {
        windowView(containing: blockID)?.blockIDs ?? []
    }

    /// The zoomed pane of the window that places `blockID`.
    func zoomedBlock(inWindowOf blockID: String?) -> String? {
        guard let window = windowView(containing: blockID) else { return nil }
        return window.zoomedBlockID ?? window.tiledZoomedBlockID
    }

    /// New Tab beside `blockID`: a window in the same session.
    func newTab(besideBlock blockID: String?) async {
        await newTab(in: block(blockID ?? "")?.sessionID)
    }
}
#endif
