#if os(macOS)
import SwiftUI
import KoreWorkbench

/// Rex's menu bar: File, Edit, View, Session, Tab, Pane, Window and Help,
/// with titles from Rex 1.0.1's action catalog (`rex client inspect`) and
/// each item's live shortcut from the layered keymap.
///
/// An item runs its action through `WorkspaceActions`, the same path a key
/// takes, so the two can't disagree. Items whose action Kore can't run yet
/// are shown disabled rather than hidden, so the menus keep Rex's shape.
struct WorkspaceCommands: Commands {
    @ObservedObject var actions: WorkspaceActions
    /// Read so the menus refresh when the connection, selection or undo
    /// list changes availability.
    @ObservedObject var model: WorkspaceModel

    var body: some Commands {
        CommandGroup(replacing: .appSettings) {
            item("client.settings")
        }
        CommandGroup(after: .appSettings) {
            Divider()
            item("client.pair_device")
            item("client.agents.setup")
        }

        CommandGroup(replacing: .newItem) {
            item("client.tab.new")
            item("session.new")
            item("session.new.on_host")
            item("client.window.new")
            item("pane.new_floating")
            Divider()
            Menu("Remote Hosts") {
                item("client.host.add")
                item("client.host.connect")
                item("client.host.disconnect")
                item("client.host.switch")
                item("client.host.remove")
                Divider()
                item("client.host.forward_port")
                item("client.host.close_port_forward")
            }
        }
        CommandGroup(replacing: .saveItem) {
            item("pane.close")
            item("pane.close_others")
            item("client.tab.close")
            item("client.tab.close_others")
            item("client.window.close")
            Divider()
            item("session.undo_close")
        }

        // Copy, Paste and Select All stay AppKit's (`copy:`, `paste:`,
        // `selectAll:`), as in Rex, so they work in text fields too; the
        // terminal view answers them for the focused pane.
        CommandGroup(after: .pasteboard) {
            Divider()
            Menu("Copy Mode") {
                item("pane.copy_mode.enter")
                item("pane.copy_mode.exit")
            }
            Menu("Find") {
                item("client.find.open")
                item("client.find.next")
                item("client.find.previous")
            }
            Menu("Insert") {
                item("pane.insert_path")
                item("pane.insert_file")
                item("pane.insert_photo")
            }
        }

        CommandGroup(replacing: .sidebar) {
            item("client.palette.toggle")
            item("pane.go_to")
            item("session.switch")
            item("pane.go_to_directory")
            Divider()
            item("client.sidebar.toggle")
            item("client.sidebar.activity.toggle")
            item("client.sidebar.activity.by_priority")
            item("client.sidebar.activity.by_session")
            item("client.tab_style.toggle")
            item("client.pane_header.reveal")
            Divider()
            item("client.quick_look")
            Menu("Text Size") {
                item("client.font.increase")
                item("client.font.decrease")
                item("client.font.reset")
            }
            Menu("Scroll & Prompts") {
                item("client.scroll.top")
                item("client.scroll.bottom")
                item("client.scroll.page_up")
                item("client.scroll.page_down")
                item("client.prompt.previous")
                item("client.prompt.next")
            }
            Divider()
            item("client.navigate.back")
            item("client.navigate.forward")
        }
        CommandGroup(replacing: .toolbar) {
            item("client.window.fullscreen.toggle")
        }

        CommandMenu("Session") {
            item("session.new")
            item("session.new.on_host")
            Divider()
            item("session.select")
            item("session.next")
            item("session.previous")
            item("session.rename")
            Divider()
            item("session.collapse")
            item("session.expand")
            item("session.collapse_others")
            item("session.refresh")
            Divider()
            item("session.close")
        }

        CommandMenu("Tab") {
            item("client.tab.new")
            item("client.tab.rename")
            item("client.tab.close")
            item("client.tab.close_others")
            Divider()
            item("client.tab.next")
            item("client.tab.previous")
            Menu("Go to Tab") {
                ForEach(1...8, id: \.self) { index in
                    item("client.tab.goto", ["index": .integer(index)], title: "Tab \(index)")
                }
                item("client.tab.goto", ["index": .integer(-1)], title: "Last Tab")
            }
            item("client.sidebar.filter.focus")
            Divider()
            item("client.tab.move.forward")
            item("client.tab.move.backward")
            item("client.tab.move_to_next_session")
            item("client.tab.move_to_previous_session")
            item("client.tab.move_to_new_window")
            Divider()
            item("client.tab.unread")
            item("client.tab.mute")
        }

        CommandMenu("Pane") {
            item("pane.split.auto")
            item("pane.split.right")
            item("pane.split.down")
            item("pane.split.left")
            item("pane.split.up")
            item("pane.balance")
            Divider()
            item("pane.focus.left")
            item("pane.focus.right")
            item("pane.focus.up")
            item("pane.focus.down")
            item("pane.focus_next")
            item("pane.focus_previous")
            Divider()
            item("pane.move.left")
            item("pane.move.right")
            item("pane.move.up")
            item("pane.move.down")
            item("pane.move_to_new_tab")
            item("pane.move_to_tab")
            Divider()
            item("pane.zoom")
            item("pane.float")
            item("pane.minimize_floating")
            item("pane.minimize_all_floating")
            Divider()
            item("pane.rename")
            item("pane.copy_id")
            item("pane.close")
            item("pane.close_others")
        }

        CommandGroup(replacing: .help) {
            item("client.onboarding")
            item("client.version.copy")
            item("client.debug.copy")
            item("client.diagnostics")
        }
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
