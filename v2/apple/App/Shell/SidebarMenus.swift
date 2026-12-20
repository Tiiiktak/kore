#if os(macOS)
import SwiftUI
import KoreDesign
import KoreWorkbench
import KoreProtocol

/// Rex's sidebar context menus, item for item
/// (`research/rex-ui-compare/rex-ax-08-*.txt`): the tab row, the session
/// header and the empty sidebar. Items run through
/// `WorkspaceActions.perform`, so they show the live shortcut and are
/// enabled exactly when the action can run; items Kore has no backend for
/// stay visible and disabled.
enum SidebarMenus {
    /// Tab row: Rename Tab…, Mute Tab, Mark as Unread ⌥⌘U, —, Move Tab Up
    /// ⌃⇧↑, Move Tab Down ⌃⇧↓, Move to Session ▸, —, Close Tab ⌥⌘W. Rex
    /// runs them on the clicked row, so the row is selected first.
    struct TabRow: View {
        @EnvironmentObject private var model: WorkspaceModel
        @EnvironmentObject private var shell: ShellState
        let tab: KoreTabRef

        var body: some View {
            let select = { model.select(tab: tab) }
            let isMuted = model.mutedTabs.contains(tab)
            let isUnread = model.unreadTabs.contains(tab)
            ActionItem("client.tab.rename", title: ShellL10n.tr("sidebar.menu.tab.rename"), before: select)
            ActionItem("client.tab.mute", title: isMuted ? ShellL10n.tr("sidebar.menu.tab.unmute") : ShellL10n.tr("sidebar.menu.tab.mute"), before: select)
            ActionItem("client.tab.unread", title: isUnread ? ShellL10n.tr("sidebar.menu.tab.mark_read") : ShellL10n.tr("sidebar.menu.tab.mark_unread"), before: select)
            Button(ShellL10n.tr("panel.context.share")) {
                select()
                let rep = model.representativeBlock(of: tab)
                let title = model.window(tab).map { SidebarText.tabTitle($0, in: model) }
                shell.openShare(sessionID: tab.sessionID, blockID: rep, title: title)
            }
            .disabled(!model.connected)
            Divider()
            ActionItem("client.tab.move.backward", title: ShellL10n.tr("sidebar.menu.tab.move_up"), before: select)
            ActionItem("client.tab.move.forward", title: ShellL10n.tr("sidebar.menu.tab.move_down"), before: select)
            Menu(ShellL10n.tr("sidebar.menu.tab.move_to_session")) {
                ForEach(model.sessions.filter { $0 != tab.sessionID }, id: \.self) { session in
                    Button(model.sessionLabel(session)) { model.moveTab(tab, to: session) }
                }
            }
            .disabled(model.sessions.count < 2)
            ActionItem("client.tab.move_to_new_window", title: ShellL10n.tr("sidebar.menu.tab.move_to_new_window"), before: select)
            Divider()
            ActionItem("client.tab.close", title: ShellL10n.tr("sidebar.tab.close"), before: select)
            ActionItem("client.tab.close_others", title: ShellL10n.tr("sidebar.menu.tab.close_others"), before: select)
        }
    }

    /// Session header: New Tab in Session, —, Rename Session…, Share Session,
    /// Copy Session Link, —, Move Session Up, Move Session Down, —, Close Session.
    struct SessionHeader: View {
        @EnvironmentObject private var model: WorkspaceModel
        @EnvironmentObject private var shell: ShellState
        let session: String

        var body: some View {
            let select = { model.select(session: session) }
            let index = model.sessions.firstIndex(of: session) ?? 0
            ActionItem("client.tab.new", title: ShellL10n.tr("sidebar.menu.session.new_tab_here"), before: select, showsShortcut: false)
            Divider()
            ActionItem("session.rename", title: ShellL10n.tr("sidebar.menu.session.rename"), before: select)
            Button(ShellL10n.tr("panel.context.share")) {
                select()
                let firstBlock = model.view(session)?.activeWindow?.blockIDs.first
                shell.openShare(sessionID: session, blockID: firstBlock, title: model.sessionLabel(session))
            }
            .disabled(!model.connected)
            Button(ShellL10n.tr("sidebar.menu.session.copy_link")) {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(model.sessionLink(for: session), forType: .string)
            }
            .disabled(!model.connected)
            Divider()
            Button(ShellL10n.tr("sidebar.menu.session.move_up")) { model.moveSession(session, by: -1) }.disabled(index == 0)
            Button(ShellL10n.tr("sidebar.menu.session.move_down")) { model.moveSession(session, by: 1) }.disabled(index >= model.sessions.count - 1)
            Divider()
            ActionItem("session.close", title: ShellL10n.tr("sidebar.menu.session.close"), before: select)
        }
    }

    /// Empty sidebar: New Tab ⌘T, —, Rename Session…, Close Session, —, New
    /// Session ⌘N, Add Remote Host…, —, Customize View ▸.
    struct EmptySidebar: View {
        @EnvironmentObject private var model: WorkspaceModel
        @EnvironmentObject private var shell: ShellState
        let session: String?

        var body: some View {
            ActionItem("client.tab.new", title: ShellL10n.tr("workspace.empty.tabs.action"))
            Divider()
            ActionItem("session.rename", title: ShellL10n.tr("sidebar.menu.session.rename"))
            ActionItem("session.close", title: ShellL10n.tr("sidebar.menu.session.close"))
            Divider()
            Button(ShellL10n.tr("sidebar.menu.session.new")) { Task { await shell.newSession(model) } }
                .keyboardShortcut(WorkspaceActions.shared.shortcut("session.new"))
                .disabled(!WorkspaceActions.shared.canPerform(KoreActionInvocation(action: "session.new")))
            Button(ShellL10n.tr("sidebar.menu.hosts_manage")) { shell.openHostsCenter() }
            ActionItem("client.host.add", title: ShellL10n.tr("sidebar.menu.host_add"))
            Divider()
            CustomizeViewMenu()
        }
    }

    /// One action as a menu item.
    struct ActionItem: View {
        let action: String
        let title: String
        var before: (() -> Void)?
        var showsShortcut = true

        init(_ action: String, title: String, before: (() -> Void)? = nil, showsShortcut: Bool = true) {
            self.action = action
            self.title = title
            self.before = before
            self.showsShortcut = showsShortcut
        }

        var body: some View {
            let actions = WorkspaceActions.shared
            Button(title) {
                before?()
                actions.perform(action)
            }
            .keyboardShortcut(showsShortcut ? actions.shortcut(action) : nil)
            .disabled(!actions.canPerform(KoreActionInvocation(action: action)))
        }
    }
}

/// View > Customize View as the empty-sidebar menu shows it: the View
/// menu's items plus Tab Buttons and Pane Buttons.
struct CustomizeViewMenu: View {
    @ObservedObject private var settings = KoreSettingsWindowController.shared.store
    @AppStorage(PaneButtonVisibility.splitRightKey) private var showSplitRight = true
    @AppStorage(PaneButtonVisibility.splitDownKey) private var showSplitDown = true
    @AppStorage(PaneButtonVisibility.floatKey) private var showFloat = true
    @AppStorage(PaneButtonVisibility.zoomKey) private var showZoom = true
    @AppStorage(PaneButtonVisibility.minimizeKey) private var showMinimize = true
    @AppStorage(PaneButtonVisibility.closeKey) private var showClose = true

    var body: some View {
        Menu("Customize View") {
            SidebarMenus.ActionItem("client.theme.change", title: "Change Theme…")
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
            Divider()
            Menu("Pane Buttons") {
                Toggle("Split Right", isOn: $showSplitRight)
                Toggle("Split Down", isOn: $showSplitDown)
                Toggle("Float Pane", isOn: $showFloat)
                Toggle("Zoom Pane", isOn: $showZoom)
                Toggle("Minimize Floating Window", isOn: $showMinimize)
                Toggle("Close Pane", isOn: $showClose)
            }
        }
    }

    @ViewBuilder
    private func choice(_ key: String, _ options: [(value: String, title: String)]) -> some View {
        ForEach(options, id: \.value) { option in
            Toggle(option.title, isOn: Binding(
                get: { settings.choice(forKey: key) == option.value },
                set: { if $0 { settings.setChoice(option.value, forKey: key) } }))
        }
    }
}
#endif
