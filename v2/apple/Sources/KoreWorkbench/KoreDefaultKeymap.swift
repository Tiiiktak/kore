import Foundation

/// Rex 1.0.1's built-in Mac key bindings, as data.
///
/// The rows were recovered from the static table in Rex.app. For a key with
/// several bindings (cmd+w, shift+cmd+g) the table lists the binding a client
/// tries first before the fallback, which is what the descriptions say:
/// pane.close before client.close ("closes the tab or window when there is no
/// pane"), client.find.previous before pane.go_to_directory ("goes to a
/// directory otherwise"). `layer` binds the rows in reverse, because a later
/// binding sits above an earlier one (client.keymap.txt), so the resolved
/// keymap lists them top-first in table order.
public enum KoreDefaultKeymap {
    /// The layer name, which every default binding reports as its `source`.
    public static let layerName = "default"

    /// One row of the table: the key in the spelling the table uses, the
    /// action and its arguments, and what the binding does.
    public struct Row: Sendable, Equatable {
        public var key: String
        public var action: String
        public var args: KoreJSONValue?
        public var description: String
    }

    private static func row(_ key: String, _ action: String, args: KoreJSONValue? = nil,
                            _ description: String) -> Row {
        Row(key: key, action: action, args: args, description: description)
    }

    /// The 86 rows in table order.
    public static let rows: [Row] = [
        row("cmd+shift+n", "client.window.new", "opens a new window"),
        row("cmd+shift+w", "client.window.close", "closes the window"),
        row("cmd+ctrl+f", "client.window.fullscreen.toggle", "toggles full screen"),
        row("cmd+w", "pane.close", "closes the pane"),
        row("cmd+w", "client.close", "closes the tab or window when there is no pane"),
        row("cmd+shift+p", "client.palette.toggle", "opens the command palette"),
        row("cmd+,", "client.settings", "opens Settings"),
        row("cmd+shift+,", "client.diagnostics", "opens Diagnostics"),
        row("cmd+shift+u", "client.update.accept", "installs a waiting update"),
        row("cmd+alt+shift+u", "client.update.accept_when_idle", "installs a waiting update once Rex is idle"),
        row("cmd+shift+.", "client.notice.dismiss", "dismisses a notice"),
        row("cmd+n", "session.new", "creates a session"),
        row("cmd+alt+n", "session.new.on_host", "creates a session on a host you choose"),
        row("cmd+k", "session.switch", "opens the session picker"),
        row("cmd+p", "pane.go_to", "opens the tree of sessions, tabs, and panes"),
        row("cmd+r", "session.refresh", "refreshes the session list"),
        row("cmd+shift+t", "session.undo_close", "reopens the last pane you closed"),
        row("cmd+t", "client.tab.new", "opens a new tab"),
        row("cmd+alt+w", "client.tab.close", "closes the tab"),
        row("ctrl+tab", "client.tab.next", "goes to the next tab"),
        row("cmd+shift+]", "client.tab.next", "goes to the next tab"),
        row("ctrl+shift+tab", "client.tab.previous", "goes to the previous tab"),
        row("cmd+shift+[", "client.tab.previous", "goes to the previous tab"),
        row("cmd+[Digit1]", "client.tab.goto", args: ["index": 1], "goes to tab 1"), // args inferred from description
        row("cmd+[Digit2]", "client.tab.goto", args: ["index": 2], "goes to tab 2"), // args inferred from description
        row("cmd+[Digit3]", "client.tab.goto", args: ["index": 3], "goes to tab 3"), // args inferred from description
        row("cmd+[Digit4]", "client.tab.goto", args: ["index": 4], "goes to tab 4"), // args inferred from description
        row("cmd+[Digit5]", "client.tab.goto", args: ["index": 5], "goes to tab 5"), // args inferred from description
        row("cmd+[Digit6]", "client.tab.goto", args: ["index": 6], "goes to tab 6"), // args inferred from description
        row("cmd+[Digit7]", "client.tab.goto", args: ["index": 7], "goes to tab 7"), // args inferred from description
        row("cmd+[Digit8]", "client.tab.goto", args: ["index": 8], "goes to tab 8"), // args inferred from description
        row("cmd+[Digit9]", "client.tab.goto", args: ["index": -1], "goes to the last tab"), // args inferred from description
        row("ctrl+shift+up", "client.tab.move.backward", "moves the tab left"),
        row("ctrl+shift+down", "client.tab.move.forward", "moves the tab right"),
        row("cmd+alt+u", "client.tab.unread", "marks the tab as unread or read"),
        row("cmd+d", "pane.split.right", "splits the pane to the right"),
        row("cmd+shift+right", "pane.split.right", "splits the pane to the right"),
        row("cmd+shift+d", "pane.split.down", "splits the pane downward"),
        row("cmd+shift+down", "pane.split.down", "splits the pane downward"),
        row("cmd+shift+left", "pane.split.left", "splits the pane to the left"),
        row("cmd+shift+up", "pane.split.up", "splits the pane upward"),
        row("cmd+enter", "pane.split.auto", "splits the pane along its longer side"),
        row("cmd+alt+left", "pane.focus.left", "focuses the pane to the left"),
        row("cmd+alt+right", "pane.focus.right", "focuses the pane to the right"),
        row("cmd+alt+up", "pane.focus.up", "focuses the pane above"),
        row("cmd+alt+down", "pane.focus.down", "focuses the pane below"),
        row("cmd+alt+shift+left", "pane.move.left", "moves the pane left"),
        row("cmd+alt+shift+right", "pane.move.right", "moves the pane right"),
        row("cmd+alt+shift+up", "pane.move.up", "moves the pane up"),
        row("cmd+alt+shift+down", "pane.move.down", "moves the pane down"),
        row("cmd+]", "pane.focus_next", "focuses the next pane"),
        row("cmd+[", "pane.focus_previous", "focuses the previous pane"),
        row("cmd+alt+[", "client.navigate.back", "goes back to the previous place"),
        row("cmd+alt+]", "client.navigate.forward", "goes forward to the next place"),
        row("cmd+shift+enter", "pane.zoom", "zooms the pane"),
        row("cmd+alt+enter", "pane.float", "floats the pane over the layout"),
        row("cmd+alt+m", "pane.minimize_floating", "minimizes the floating window, or shows it again"),
        row("cmd+alt+shift+enter", "pane.minimize_all_floating", "minimizes every floating window, or shows them all again"),
        row("cmd+ctrl+i", "pane.insert_path", "inserts a path"),
        row("cmd+backspace", "pane.send_key", args: ["key": "ctrl+u"], "clears the input line in the shell"), // recovered, args inferred from description
        row("cmd+left", "pane.send_key", args: ["key": "ctrl+a"], "moves to the start of the line in the shell"), // recovered, args inferred from description
        row("cmd+right", "pane.send_key", args: ["key": "ctrl+e"], "moves to the end of the line in the shell"), // recovered, args inferred from description
        row("alt+left", "pane.send_key", args: ["key": "alt+b"], "moves a word left in the shell"), // recovered, args inferred from description
        row("alt+right", "pane.send_key", args: ["key": "alt+f"], "moves a word right in the shell"), // recovered, args inferred from description
        row("cmd+up", "client.prompt.previous", "jumps to the previous shell prompt"),
        row("cmd+down", "client.prompt.next", "jumps to the next shell prompt"),
        row("cmd+home", "client.scroll.top", "scrolls to the top of the scrollback"),
        row("cmd+end", "client.scroll.bottom", "scrolls to the bottom"),
        row("cmd+pageup", "client.scroll.page_up", "scrolls up a page"),
        row("cmd+pagedown", "client.scroll.page_down", "scrolls down a page"),
        row("cmd+y", "client.quick_look", "previews the links on screen in Quick Look"),
        row("cmd+f", "client.find.open", "opens find"),
        row("cmd+g", "client.find.next", "finds the next match"),
        row("cmd+shift+g", "client.find.previous", "finds the previous match while find is open"),
        row("cmd+shift+g", "pane.go_to_directory", "goes to a directory otherwise"),
        row("cmd+shift+=", "client.font.increase", "increases the font size"),
        row("cmd+=", "client.font.increase", "increases the font size"),
        row("cmd+-", "client.font.decrease", "decreases the font size"),
        row("cmd+[Digit0]", "client.font.reset", "resets the font size"),
        row("cmd+/", "client.sidebar.toggle", "toggles the sidebar"),
        row("cmd+.", "client.sidebar.activity.toggle", "toggles the activity sidebar"),
        row("cmd+alt+f", "client.sidebar.filter.focus", "moves the keyboard into the tab filter"),
        row("cmd+shift+s", "client.tab_style.toggle", "toggles the toolbar layout"),
        row("cmd+alt+t", "client.toolbar.reveal", "shows the toolbar for a few seconds"),
        row("cmd+alt+shift+t", "client.pane_header.reveal", "shows the pane header for a few seconds"),
        row("cmd+shift+c", "pane.copy_mode.enter", "enters copy mode"),
    ]

    /// The rows as bindings, in the order the layer binds them.
    public static var bindings: [KoreBinding] {
        rows.reversed().map { row in
            KoreBinding(keys: KoreKeySequence(elements: [row.key]), action: row.action,
                        args: row.args, description: row.description)
        }
    }

    /// The `default` layer, the lowest in Kore's keymap.
    public static var layer: KoreKeymapLayer {
        KoreKeymapLayer(name: layerName, bindings: bindings)
    }
}
