#if os(macOS)
import AppKit
import KoreDesign
import SwiftUI

/// Dedicated macOS Settings window controller mirroring Rex's `SettingsWindowController`:
/// 9-tab category sidebar, live cross-tab search with match highlighting, Back/Forward
/// navigation history, and KoreDesign Glass/Classic sidebar backdrop.
@MainActor
public final class KoreSettingsWindowController: NSWindowController, NSWindowDelegate {
    public static let shared = KoreSettingsWindowController()

    public let store: KoreSettingsStore
    let viewModel: KoreSettingsViewModel

    public init(
        store: KoreSettingsStore = KoreSettingsStore(),
        initialTab: KoreSettingsTab = .general
    ) {
        self.store = store
        self.viewModel = KoreSettingsViewModel(initialTab: initialTab)

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 840, height: 620),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        window.title = "Settings"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.toolbarStyle = .unified
        window.isReleasedWhenClosed = false
        window.minSize = NSSize(width: 720, height: 500)
        window.setFrameAutosaveName("KoreSettingsWindow")
        window.center()

        let hosting = NSHostingController(
            rootView: KoreSettingsRootView(store: store, viewModel: viewModel)
        )
        window.contentViewController = hosting

        super.init(window: window)
        window.delegate = self
    }

    public func windowWillClose(_ notification: Notification) {
        KoreSettingsModelBridge.shared.detach()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not supported")
    }

    /// Presents the Settings window, optionally navigating to a specific tab.
    public func show(tab: KoreSettingsTab? = nil) {
        KoreSettingsModelBridge.shared.attachIfNeeded()
        if let tab {
            viewModel.selectTab(tab)
        }
        showWindow(nil)
        window?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    /// Opens Settings directly to Shortcuts and begins recording a binding for `actionID`
    /// (wired from Command Palette's `⌘↩` Change Keybinding).
    public func showShortcutEditor(forAction actionID: String) {
        KoreSettingsModelBridge.shared.attachIfNeeded()
        viewModel.selectTab(.shortcuts)
        viewModel.editingShortcutActionID = actionID
        viewModel.spotlightID = "shortcut.\(actionID)"
        showWindow(nil)
        window?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }
}
#endif
