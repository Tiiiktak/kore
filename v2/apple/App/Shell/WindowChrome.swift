#if os(macOS)
import AppKit
import SwiftUI

/// Gives the workspace window Rex's chrome: a full-size content view with
/// no title text, the traffic lights inside the sidebar's top row, and a
/// frame saved under Rex's autosave name.
///
/// Rex's capture puts the traffic lights on a row centred 25 pt from the
/// top, which is where AppKit places them for a unified toolbar; an empty
/// toolbar gives that height without drawing anything.
struct WorkspaceWindowChrome: NSViewRepresentable {
    /// Called with the window once the view is in it.
    var onWindow: ((NSWindow) -> Void)? = nil

    func makeNSView(context: Context) -> NSView {
        let view = ChromeProbeView()
        let onWindow = onWindow
        view.onWindow = { window in
            Self.configure(window)
            onWindow?(window)
        }
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {}

    @MainActor static func configure(_ window: NSWindow) {
        window.styleMask.insert(.fullSizeContentView)
        window.titlebarAppearsTransparent = true
        window.titleVisibility = .hidden
        window.isMovableByWindowBackground = false
        // Glass needs a see-through window; Classic draws an opaque canvas
        // over it, so this costs nothing visible there.
        window.isOpaque = false
        window.backgroundColor = .clear
        if window.toolbar == nil {
            let toolbar = NSToolbar(identifier: "kore.workspace")
            toolbar.showsBaselineSeparator = false
            toolbar.displayMode = .iconOnly
            window.toolbar = toolbar
        }
        window.toolbarStyle = .unified
        // Rex: `NSWindow Frame Workspace`.
        window.setFrameAutosaveName("Workspace")
    }
}

private final class ChromeProbeView: NSView {
    var onWindow: ((NSWindow) -> Void)?
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if let window { onWindow?(window) }
    }
}

/// Lets empty chrome drag the window, like Rex's `WindowDragGestureView`.
struct WindowDragArea: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView { DragView() }
    func updateNSView(_ nsView: NSView, context: Context) {}

    private final class DragView: NSView {
        override var mouseDownCanMoveWindow: Bool { true }
        override func mouseDown(with event: NSEvent) {
            if event.clickCount == 2 {
                window?.performZoom(nil)
            } else {
                window?.performDrag(with: event)
            }
        }
    }
}
#endif
