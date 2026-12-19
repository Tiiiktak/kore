#if os(iOS)
import UIKit
import SwiftUI
import KoreProtocol
import KoreTerminalCore
import KoreWorkbench

typealias IOSActionArgs = KoreWorkbench.KoreJSONValue

/// Bridges UIKit `UIKey` hardware keyboard presses to `KoreWorkbench`'s `KoreKeyPress`
/// and turns `KoreKeyChord` into SwiftUI `KeyboardShortcut` for the iPadOS menu bar.
enum KoreIOSKeyChord {
    static func modifiers(_ flags: UIKeyModifierFlags) -> KoreModifiers {
        var mods: KoreModifiers = []
        if flags.contains(.control) { mods.insert(.ctrl) }
        if flags.contains(.alternate) { mods.insert(.alt) }
        if flags.contains(.shift) { mods.insert(.shift) }
        if flags.contains(.command) { mods.insert(.cmd) }
        return mods
    }

    static func physicalKey(_ key: KoreTerminalCore.KorePhysicalKey) -> KoreWorkbench.KorePhysicalKey? {
        let name = String(describing: key)
        let code = name.count == 1 ? "Key" + name.uppercased() : name.prefix(1).uppercased() + name.dropFirst()
        return KoreWorkbench.KorePhysicalKey(code: code)
    }

    private static let usCharacters: [KoreWorkbench.KorePhysicalKey: Character] = {
        var map: [KoreWorkbench.KorePhysicalKey: Character] = [
            .backquote: "`", .backslash: "\\", .bracketLeft: "[", .bracketRight: "]", .comma: ",",
            .equal: "=", .minus: "-", .period: ".", .quote: "'", .semicolon: ";", .slash: "/",
        ]
        for key in KoreWorkbench.KorePhysicalKey.allCases {
            let code = key.rawValue
            if code.hasPrefix("Key"), code.count == 4 { map[key] = Character(code.suffix(1).lowercased()) }
            if code.hasPrefix("Digit"), code.count == 6 { map[key] = Character(String(code.suffix(1))) }
        }
        return map
    }()

    private static let namedMap: [KoreTerminalCore.KorePhysicalKey: KoreNamedKey] = [
        .enter: .enter, .numpadEnter: .enter, .escape: .esc, .tab: .tab, .space: .space,
        .backspace: .backspace, .delete: .delete, .insert: .insert, .home: .home, .end: .end,
        .pageUp: .pageup, .pageDown: .pagedown, .arrowLeft: .left, .arrowRight: .right,
        .arrowDown: .down, .arrowUp: .up,
    ]

    static func press(for key: UIKey, isRepeat: Bool = false) -> KoreKeyPress? {
        let mods = modifiers(key.modifierFlags)
        let terminalPhysical = KoreTerminalCore.KorePhysicalKey(hidUsage: key.keyCode.rawValue)
        let wbPhysical = terminalPhysical.flatMap(physicalKey)
        let physicalChord = wbPhysical.map { KoreKeyChord(.physical($0), modifiers: mods) }

        let layoutKey: KoreKey?
        if let tp = terminalPhysical, let named = namedMap[tp] {
            layoutKey = .named(named)
        } else if let wbPhysical, wbPhysical.rawValue.hasPrefix("F"), let n = Int(wbPhysical.rawValue.dropFirst()) {
            layoutKey = .function(n)
        } else if let ch = key.charactersIgnoringModifiers.lowercased().first,
                  key.charactersIgnoringModifiers.count == 1,
                  ch.isASCII,
                  KoreKey.readableCharacters.contains(ch) {
            layoutKey = .character(ch)
        } else if let wbPhysical, let ch = usCharacters[wbPhysical] {
            layoutKey = .character(ch)
        } else {
            layoutKey = nil
        }

        guard let layoutKey else {
            return physicalChord.map { KoreKeyPress($0, isRepeat: isRepeat) }
        }
        return KoreKeyPress(KoreKeyChord(layoutKey, modifiers: mods), physical: physicalChord, isRepeat: isRepeat)
    }

    static func keyboardShortcut(_ chord: KoreKeyChord) -> KeyboardShortcut? {
        let equivalent: KeyEquivalent
        switch chord.key {
        case .character(let c):
            equivalent = KeyEquivalent(c)
        case .physical(let p):
            guard let c = usCharacters[p] else { return nil }
            equivalent = KeyEquivalent(c)
        case .function:
            return nil
        case .named(let n):
            switch n {
            case .enter: equivalent = .return
            case .esc: equivalent = .escape
            case .tab: equivalent = .tab
            case .space: equivalent = .space
            case .backspace: equivalent = .delete
            case .delete: equivalent = .deleteForward
            case .home: equivalent = .home
            case .end: equivalent = .end
            case .pageup: equivalent = .pageUp
            case .pagedown: equivalent = .pageDown
            case .up: equivalent = .upArrow
            case .down: equivalent = .downArrow
            case .left: equivalent = .leftArrow
            case .right: equivalent = .rightArrow
            case .insert: return nil
            }
        }
        var mods: EventModifiers = []
        if chord.modifiers.contains(.ctrl) { mods.insert(.control) }
        if chord.modifiers.contains(.alt) { mods.insert(.option) }
        if chord.modifiers.contains(.shift) { mods.insert(.shift) }
        if chord.modifiers.contains(.cmd) { mods.insert(.command) }
        return KeyboardShortcut(equivalent, modifiers: mods)
    }
}

/// Runs Rex's `KoreWorkbench` action catalog and keymap on iOS / iPadOS for hardware keyboard
/// shortcuts and the iPadOS menu bar.
@MainActor
final class IOSWorkspaceActions: ObservableObject {
    static let shared = IOSWorkspaceActions()

    let catalog = KoreActionCatalog.rexMac
    @Published private(set) var keymap: KoreKeymap
    weak var model: WorkspaceModel?
    var toggleSidebar: (() -> Void)?
    var openSettings: (() -> Void)?
    var openConnect: (() -> Void)?

    private var router: KoreKeyRouter

    init() {
        let map = (try? KoreKeymap()) ?? (try! KoreKeymap(defaults: [], actions: nil))
        keymap = map
        router = KoreKeyRouter(keymap: map, sequenceTimeout: 2)
        router.isAvailable = { invocation in
            MainActor.assumeIsolated { IOSWorkspaceActions.shared.canPerform(invocation) }
        }
    }

    func install(model: WorkspaceModel) {
        self.model = model
    }

    func title(_ action: String) -> String {
        catalog[action]?.title ?? action
    }

    func shortcut(_ action: String, _ args: IOSActionArgs? = nil) -> KeyboardShortcut? {
        for keys in keymap.effectiveKeys(for: action, args: args) where !keys.isSequence {
            if let chord = keys.keys.first?.chord, let shortcut = KoreIOSKeyChord.keyboardShortcut(chord) {
                return shortcut
            }
        }
        return nil
    }

    /// Routes a hardware keyboard press through `KoreKeyRouter`.
    /// Returns `true` when the keymap consumed the key so it is not forwarded to the PTY.
    func handleHardwareKey(_ key: UIKey, isRepeat: Bool = false) -> Bool {
        guard key.modifierFlags.contains(.command) || router.pending != nil || router.activeMode != nil else {
            return false
        }
        guard let press = KoreIOSKeyChord.press(for: key, isRepeat: isRepeat) else { return false }
        let route = router.route(press, now: ProcessInfo.processInfo.systemUptime)
        switch route {
        case .forward:
            return false
        case .swallowed, .pending:
            return true
        case .perform(let perform):
            execute(perform.invocation)
            return true
        }
    }

    func perform(_ action: String, _ args: IOSActionArgs? = nil) {
        let invocation = KoreActionInvocation(action: action, args: args)
        router.perform(invocation)
        execute(invocation)
    }

    func canPerform(_ invocation: KoreActionInvocation) -> Bool {
        let action = catalog.canonical(invocation).action
        let connected = model?.connected == true
        let hasPane = connected && model?.selectedBlock != nil
        switch action {
        case "pane.split", "pane.close", "pane.zoom", "pane.focus", "pane.focus_next", "pane.focus_previous",
             "pane.select_all", "pane.copy", "pane.paste",
             "client.scroll.top", "client.scroll.bottom", "client.scroll.page_up", "client.scroll.page_down",
             "client.tab.close":
            return hasPane
        case "client.tab.new", "session.new", "session.refresh", "client.tab.next", "client.tab.previous",
             "client.tab.goto", "client.host.disconnect":
            return connected
        case "session.undo_close":
            return connected && model?.undoCloseEntries.isEmpty == false
        case "client.sidebar.toggle":
            return toggleSidebar != nil
        case "client.settings":
            return openSettings != nil
        case "client.host.connect":
            return openConnect != nil
        default:
            return false
        }
    }

    private func execute(_ invocation: KoreActionInvocation) {
        guard canPerform(invocation), let model else { return }
        let resolved = catalog.canonical(invocation)
        let args = resolved.args
        let selected = model.selectedBlock

        switch resolved.action {
        case "pane.split":
            guard let id = selected else { return }
            let rawDir = args?["direction"]?.stringValue ?? "right"
            let direction = rawDir == "auto" ? "right" : rawDir
            Task { await model.split(block: id, direction: direction) }
        case "pane.close", "client.tab.close":
            if let id = selected { Task { await model.closeBlock(id) } }
        case "pane.zoom":
            if let id = selected { Task { await model.zoom(block: id) } }
        case "pane.focus":
            guard let dir = args?["direction"]?.stringValue.flatMap(KoreFocusDirection.init(rawValue:)),
                  let window = focusWindow,
                  let target = KoreFocusNavigation.neighbor(dir, in: window, wrap: args?["wrap"]?.boolValue ?? true)
            else { return }
            selectBlockAndSession(target, in: model)
        case "pane.focus_next", "pane.focus_previous":
            guard let window = focusWindow else { return }
            let next = resolved.action == "pane.focus_next"
                ? KoreFocusNavigation.nextPane(in: window, wrap: true)
                : KoreFocusNavigation.previousPane(in: window, wrap: true)
            if let next { selectBlockAndSession(next, in: model) }
        case "client.tab.new", "session.new":
            Task { await model.createBlock() }
        case "client.tab.next", "client.tab.previous":
            let order = model.tabOrder
            guard !order.isEmpty else { return }
            let index = selected.flatMap(order.firstIndex(of:)) ?? 0
            let step = resolved.action == "client.tab.next" ? 1 : order.count - 1
            selectBlockAndSession(order[(index + step) % order.count], in: model)
        case "client.tab.goto":
            let order = model.tabOrder
            guard let index = args?["index"]?.numberValue.map({ Int($0) }), !order.isEmpty else { return }
            if index == -1 {
                selectBlockAndSession(order[order.count - 1], in: model)
            } else if (1...order.count).contains(index) {
                selectBlockAndSession(order[index - 1], in: model)
            }
        case "session.refresh":
            Task { await model.refresh() }
        case "session.undo_close":
            if let entry = model.undoCloseEntries.first { Task { await model.restoreUndoClose(entry) } }
        case "client.sidebar.toggle":
            toggleSidebar?()
        case "client.settings":
            openSettings?()
        case "client.host.connect":
            openConnect?()
        case "client.host.disconnect":
            model.disconnect()
        case "client.scroll.top":
            if let id = selected { model.scrollTerminal(blockID: id, lines: Int(Int32.max)) }
        case "client.scroll.bottom":
            if let id = selected { model.scrollTerminalToBottom(blockID: id) }
        case "client.scroll.page_up":
            if let id = selected { model.scrollTerminal(blockID: id, lines: max(1, (model.terminalPanes[id]?.viewport.rows ?? 24) - 1)) }
        case "client.scroll.page_down":
            if let id = selected { model.scrollTerminal(blockID: id, lines: -max(1, (model.terminalPanes[id]?.viewport.rows ?? 24) - 1)) }
        case "pane.select_all":
            if let id = selected { model.selectAllTerminal(blockID: id) }
        case "pane.copy":
            if let id = selected, let text = model.terminalSelectedText(blockID: id) {
                UIPasteboard.general.string = text
            }
        case "pane.paste":
            if let id = selected, let text = UIPasteboard.general.string {
                model.sendTerminalPaste(blockID: id, text)
            }
        default:
            break
        }
    }

    private func selectBlockAndSession(_ blockID: String, in model: WorkspaceModel) {
        if let sid = model.block(blockID)?.sessionID, sid != model.selectedSession {
            model.select(session: sid)
        }
        model.select(block: blockID)
    }

    private var focusWindow: KoreWindowView? {
        guard var window = model?.objectModel?.view.windows.first else { return nil }
        if let selected = model?.selectedBlock { window.focusedBlockID = selected }
        return window
    }
}

/// Native iPadOS 26 menu bar commands driven by `KoreWorkbench` (spec §2.4 / S8).
struct IOSWorkspaceCommands: Commands {
    @ObservedObject var actions: IOSWorkspaceActions
    @ObservedObject var model: WorkspaceModel

    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            item("client.tab.new")
            item("session.new")
            Divider()
            item("client.host.connect")
            item("client.host.disconnect")
        }
        CommandGroup(replacing: .saveItem) {
            item("pane.close")
            item("client.tab.close")
            Divider()
            item("session.undo_close")
        }
        CommandGroup(replacing: .sidebar) {
            item("client.sidebar.toggle")
            Divider()
            item("client.scroll.top")
            item("client.scroll.bottom")
            item("client.scroll.page_up")
            item("client.scroll.page_down")
        }
        CommandMenu("Tab") {
            item("client.tab.new")
            item("client.tab.close")
            Divider()
            item("client.tab.next")
            item("client.tab.previous")
            Menu("Go to Tab") {
                ForEach(1...8, id: \.self) { index in
                    item("client.tab.goto", ["index": .integer(index)], title: "Tab \(index)")
                }
                item("client.tab.goto", ["index": .integer(-1)], title: "Last Tab")
            }
        }
        CommandMenu("Pane") {
            item("pane.split.right")
            item("pane.split.down")
            Divider()
            item("pane.focus.left")
            item("pane.focus.right")
            item("pane.focus.up")
            item("pane.focus.down")
            item("pane.focus_next")
            item("pane.focus_previous")
            Divider()
            item("pane.zoom")
            item("pane.close")
        }
    }

    @ViewBuilder
    private func item(_ action: String, _ args: [String: IOSActionArgs]? = nil, title: String? = nil) -> some View {
        let value = args.map(IOSActionArgs.object)
        let invocation = KoreActionInvocation(action: action, args: value)
        if let shortcut = actions.shortcut(action, value) {
            Button(title ?? actions.title(action)) { actions.perform(action, value) }
                .keyboardShortcut(shortcut)
                .disabled(!actions.canPerform(invocation))
        } else {
            Button(title ?? actions.title(action)) { actions.perform(action, value) }
                .disabled(!actions.canPerform(invocation))
        }
    }
}
#endif
