#if os(macOS)
import AppKit
import Combine
import KoreDesign
import SwiftUI

/// Dedicated macOS Settings window controller crafted to Rex & Apple HIG standards:
/// - Transparent full-size content titlebar (traffic lights sit cleanly above left Search capsule)
/// - Dynamic localized window title matching the visible Settings tab
/// - Live cross-tab search, real Back/Forward history, and live bilingual (`zh-Hans` / `en`) switching
@MainActor
public final class KoreSettingsWindowController: NSWindowController, NSWindowDelegate {
    public static let shared = KoreSettingsWindowController()

    public let store: KoreSettingsStore
    let viewModel: KoreSettingsViewModel
    private var titleCancellables: Set<AnyCancellable> = []

    public init(
        store: KoreSettingsStore = KoreSettingsStore(),
        initialTab: KoreSettingsTab = .general
    ) {
        self.store = store
        self.viewModel = KoreSettingsViewModel(initialTab: initialTab)

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 840, height: 600),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        window.title = SettingsL10n.tabTitle(initialTab)
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.isMovableByWindowBackground = true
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

        // Keep NSWindow title synced with visible tab & live language switches (HIG settings.md).
        viewModel.$history
            .sink { [weak self] hist in
                self?.window?.title = SettingsL10n.tabTitle(hist.current)
            }
            .store(in: &titleCancellables)

        SettingsLanguageStore.shared.$language
            .sink { [weak self] _ in
                guard let self else { return }
                self.window?.title = SettingsL10n.tabTitle(self.viewModel.selectedTab)
            }
            .store(in: &titleCancellables)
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
        window?.title = SettingsL10n.tabTitle(viewModel.selectedTab)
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
        window?.title = SettingsL10n.tabTitle(.shortcuts)
        showWindow(nil)
        window?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }
}
#endif
