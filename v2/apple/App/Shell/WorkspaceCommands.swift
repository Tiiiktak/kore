#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign
import KoreWorkbench

/// Rex's menu bar, item for item, as Rex 1.0.1 shows it through the
/// accessibility API (`research/rex-ui-compare/rex-menubar.txt`): the app
/// menu, File, Edit, View (with the Pane and Customize View submenus),
/// Window and Help. Rex has no Session, Tab or Pane top-level menus; tab
/// and session navigation sit in the Window menu.
///
/// Each item runs its action through `WorkspaceActions`, the same path a
/// key takes, and shows the action's live shortcut from the keymap. Titles
/// are the menu's own where they differ from the action catalog's ("Split
/// Left" for `pane.split.left`, whose catalog title is "Split Pane Left").
/// Items Kore can't run yet stay visible and disabled.
struct WorkspaceCommands: Commands {
    @ObservedObject var actions: WorkspaceActions
    /// Read so the menus refresh when the connection, selection or undo
    /// list changes availability.
    @ObservedObject var model: WorkspaceModel
    @ObservedObject var settings: KoreSettingsStore

    var body: some Commands {
        // Rex: About Rex, Check for Updates..., Settings… ⌘,, Services,
        // Hide/Show, Quit.
        CommandGroup(after: .appInfo) {
            Divider()
            Button("About & Version Info…") {
                KoreSettingsWindowController.shared.show(tab: .general)
            }
        }
        CommandGroup(replacing: .appSettings) {
            item("client.settings")
        }

        // File
        CommandGroup(replacing: .newItem) {
            item("session.new")
            item("client.window.new")
            item("client.host.add")
            item("client.tab.new")
            item("pane.go_to_directory")
            Divider()
            closeItem
            item("client.tab.close")
            item("session.close")
            item("client.window.close")
            Divider()
            item("session.undo_close", title: "Reopen Closed Pane")
        }
        CommandGroup(replacing: .saveItem) {}
        CommandGroup(replacing: .printItem) {}
        CommandGroup(replacing: .importExport) {}

        // Edit: the standard Undo…Select All stay AppKit's (`copy:`,
        // `paste:`, `selectAll:`) so they also work in text fields; the
        // terminal answers them for the focused pane.
        // Paste and Match Style ⌥⇧⌘V is AppKit's `pasteAsPlainText:`, added
        // between Paste and Delete by `MenuBarFixups`.
        CommandGroup(after: .undoRedo) {
            Button("Undo Close Pane") { actions.perform("session.undo_close") }
                .keyboardShortcut("z", modifiers: .command)
                .disabled(!actions.canPerform(KoreActionInvocation(action: "session.undo_close")))
        }
        CommandGroup(after: .pasteboard) {
            Divider()
            item("pane.insert_path")
            Menu("Find") {
                item("client.find.open")
                Divider()
                item("client.find.next")
                item("client.find.previous")
            }
        }
        CommandGroup(replacing: .textEditing) {}

        // View
        CommandGroup(replacing: .sidebar) {
            item("client.palette.toggle")
            item("session.switch")
            item("session.refresh")
            Divider()
            Button("Overview Dashboard") { actions.perform("kore.overview.toggle") }
                .disabled(!actions.canPerform(KoreActionInvocation(action: "kore.overview.toggle")))
            Button("Remote Files Explorer") { actions.perform("kore.files.open") }
                .disabled(!actions.canPerform(KoreActionInvocation(action: "kore.files.open")))
            Button("Preview Browser") { actions.perform("kore.browser.open") }
                .disabled(!actions.canPerform(KoreActionInvocation(action: "kore.browser.open")))
            Button("Host Command Center…") { actions.perform("kore.hosts.center") }
            Button("Share Current Session…") { actions.perform("kore.session.share") }
                .disabled(!actions.canPerform(KoreActionInvocation(action: "kore.session.share")))
            Divider()
            Menu("Pane") {
                item("pane.split.left", title: "Split Left")
                item("pane.split.right", title: "Split Right")
                item("pane.split.up", title: "Split Up")
                item("pane.split.down", title: "Split Down")
                item("pane.split.auto", title: "Split Best Fit")
                Divider()
                let isFloating = model.selectedBlock.flatMap { model.block($0)?.layerKind } == .floating
                item("pane.float", title: isFloating ? "Dock Pane" : "Float Pane")
                item("pane.new_floating")
                item("pane.minimize_floating")
                item("pane.minimize_all_floating")
                item("pane.lower_floating", title: "Lower Floating Window")
                item("pane.zoom")
                Divider()
                item("pane.reset", title: "Reset Terminal")
                Divider()
                item("pane.focus.left", title: "Focus Left")
                item("pane.focus.right", title: "Focus Right")
                item("pane.focus.up", title: "Focus Up")
                item("pane.focus.down", title: "Focus Down")
                item("pane.focus_previous", title: "Focus Previous Pane")
                item("pane.focus_next", title: "Focus Next Pane")
                Divider()
                item("pane.move.left")
                item("pane.move.right")
                item("pane.move.up")
                item("pane.move.down")
            }
            Divider()
            customizeView
            Divider()
            item("client.font.reset")
            item("client.font.increase")
            item("client.font.decrease")
            Divider()
            item("client.sidebar.toggle", title: actions.shell?.sidebarVisible == false ? "Show Sidebar" : "Hide Sidebar")
            item("client.sidebar.activity.toggle",
                 title: actions.shell?.showsActivity == true ? "Hide Activity" : "Show Activity")
            item("client.sidebar.filter.focus")
            Divider()
            item("client.toolbar.reveal")
            item("client.pane_header.reveal")
            Divider()
        }

        // Window: after the system's window commands, before Bring All to
        // Front, as in Rex.
        CommandGroup(after: .windowSize) {
            Divider()
            item("client.diagnostics", title: "Kore Diagnostics")
            item("client.version.copy")
            item("client.debug.copy")
            Divider()
            item("client.tab.previous")
            item("client.tab.next")
            item("client.tab.move.backward")
            item("client.tab.move.forward")
            Divider()
            item("session.previous")
            item("session.next")
        }
        // Rex's Help menu has only the search field and "Rex Help", with no
        // shortcut.
        CommandGroup(replacing: .help) {
            Button("Kore Help") { NSApp.showHelp(nil) }
        }
    }

    // MARK: View > Customize View

    @ViewBuilder private var customizeView: some View {
        Menu("Customize View") {
            item("client.theme.change")
            Divider()
            Menu("Color Scheme") {
                choice("interface.appearance.scheme", [("auto", "Auto")])
                Divider()
                choice("interface.appearance.scheme", [("light", "Light"), ("dark", "Dark")])
            }
            Menu("Toolbar Layout") {
                choice("interface.toolbar.layout", [("above", "Above"), ("below", "Below"), ("left", "Left"), ("right", "Right")])
                Divider()
                choice("interface.toolbar.auto_hide_toolbar",
                       [("always_show", "Always Show"), ("on_hover", "Show on Hover"), ("hidden", "Hidden")])
            }
            Menu("Pane Style") {
                choice("interface.panes.density", [("comfortable", "Comfortable"), ("compact", "Compact")])
                Divider()
                Menu("Pane Headers") {
                    choice("interface.panes.headers",
                           [("always_show", "Always Show"), ("on_hover", "Show on Hover"), ("hidden", "Hidden")])
                }
            }
            Menu("Interface Style") {
                choice("interface.appearance.style", [("classic", "Classic"), ("glass", "Glass")])
                Divider()
                Toggle("Tint with theme", isOn: Binding(
                    get: { settings.bool(forKey: "interface.appearance.tint") },
                    set: { settings.setBool($0, forKey: "interface.appearance.tint") }))
            }
        }
    }

    /// Checkmarked items that set one choice setting.
    @ViewBuilder
    private func choice(_ key: String, _ options: [(value: String, title: String)]) -> some View {
        ForEach(options, id: \.value) { option in
            Toggle(option.title, isOn: Binding(
                get: { settings.choice(forKey: key) == option.value },
                set: { if $0 { settings.setChoice(option.value, forKey: key) } }))
        }
    }

    // MARK: Items

    /// Rex's single ⌘W item: it closes the pane when there is one, and
    /// otherwise the tab or window (`pane.close`, then `client.close`).
    private var closeItem: some View {
        let pane = actions.canPerform(KoreActionInvocation(action: "pane.close"))
        return Button("Close") { actions.perform(pane ? "pane.close" : "client.close") }
            .keyboardShortcut(actions.shortcut("pane.close") ?? actions.shortcut("client.close"))
    }

    /// A menu item for an action: Rex's title, the live shortcut, and
    /// enabled while the workspace can run it.
    private func item(_ action: String, _ args: [String: ActionArgs]? = nil, title: String? = nil) -> some View {
        let value = args.map(ActionArgs.object)
        let invocation = KoreActionInvocation(action: action, args: value)
        return Button(title ?? actions.title(action)) { actions.perform(action, value) }
            .keyboardShortcut(actions.shortcut(action, value))
            .disabled(!actions.canPerform(invocation))
    }
}
#endif
