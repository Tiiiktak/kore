#if os(iOS)
import UIKit
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore
import KoreWorkbench

typealias IOSActionArgs = KoreWorkbench.KoreJSONValue

/// Per-window/scene shell state on iOS & iPadOS.
/// Owned by each `IOSWorkspaceRootView` via `@StateObject` so:
/// 1. Multiple iPad windows never overwrite each other's shortcut handlers (Finding 8).
/// 2. Size-class changes (Split View resize, Slide Over) preserve active pane, key row,
///    composer, sidebar visibility, and font offset (Finding 9).
@MainActor
final class IOSSceneShellState: ObservableObject {
    @Published var sidebarVisible = true
    @Published var showConnectSheet = false
    @Published var showSettingsSheet = false
    @Published var pendingOpenConnect = false
    @Published var navigationPath: [String] = []
    @Published var activeBlockID: String?
    @Published var showKeyRowBar = false
    @Published var composerExpanded = false
    @Published var fontSizeOffset: Double = 0
    /// Whether this scene is currently showing the iPad multi-pane workspace (supports sidebar toggle).
    @Published var supportsSidebar = false
    /// When the composer triggers the unsafe-paste alert, remember which block should receive
    /// Enter once the user confirms.
    var pendingEnterAfterUnsafePasteBlockID: String?

    weak var window: UIWindow?
    weak var windowScene: UIWindowScene?

    func attach(window: UIWindow?) {
        self.window = window
        self.windowScene = window?.windowScene
    }

    func toggleSidebar() {
        guard supportsSidebar else { return }
        withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
            sidebarVisible.toggle()
        }
    }

    func openSettings() {
        showSettingsSheet = true
    }

    func openConnect() {
        showConnectSheet = true
    }

    func submitComposerPaste(_ text: String, blockID: String, model: WorkspaceModel) {
        model.sendTerminalPaste(blockID: blockID, text)
        if model.unsafePaste?.blockID == blockID {
            pendingEnterAfterUnsafePasteBlockID = blockID
        } else {
            pendingEnterAfterUnsafePasteBlockID = nil
            model.sendTerminalKey(blockID: blockID, KoreKeyEvent(key: .enter))
        }
    }
}

/// Captures the hosting `UIWindow` and `UIWindowScene` for a SwiftUI root view without
/// interfering with hit testing or layout.
struct IOSWindowSceneReader: UIViewRepresentable {
    let onWindow: (UIWindow?) -> Void

    func makeUIView(context: Context) -> ObserverView {
        let view = ObserverView()
        view.backgroundColor = .clear
        view.isUserInteractionEnabled = false
        view.onWindow = onWindow
        return view
    }

    func updateUIView(_ uiView: ObserverView, context: Context) {
        uiView.onWindow = onWindow
        if let window = uiView.window {
            onWindow(window)
        }
    }

    final class ObserverView: UIView {
        var onWindow: ((UIWindow?) -> Void)?
        override func didMoveToWindow() {
            super.didMoveToWindow()
            onWindow?(window)
        }
    }
}

/// Bridges UIKit `UIKey` hardware keyboard presses to `KoreWorkbench`'s `KoreKeyPress`,
/// formats glyphs for the iPadOS menu bar, and translates `pane.send_key` spellings into
/// `KoreKeyEvent` values.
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

    /// Formats a chord as menu glyphs (`⇧⌘D`, `⌃⇥`, `⌥⌘→`).
    static func glyphs(_ chord: KoreKeyChord) -> String {
        var out = ""
        if chord.modifiers.contains(.ctrl) { out += "⌃" }
        if chord.modifiers.contains(.alt) { out += "⌥" }
        if chord.modifiers.contains(.shift) { out += "⇧" }
        if chord.modifiers.contains(.cmd) { out += "⌘" }
        switch chord.key {
        case .character(let c): out += String(c).uppercased()
        case .physical(let p): out += usCharacters[p].map { String($0).uppercased() } ?? p.rawValue
        case .function(let n): out += "F\(n)"
        case .named(let n):
            let names: [KoreNamedKey: String] = [
                .enter: "↩", .esc: "⎋", .tab: "⇥", .space: "Space", .backspace: "⌫", .delete: "⌦",
                .insert: "Ins", .home: "↖", .end: "↘", .pageup: "⇞", .pagedown: "⇟",
                .up: "↑", .down: "↓", .left: "←", .right: "→",
            ]
            out += names[n] ?? n.rawValue
        }
        return out
    }

    /// Translates a binding-style spelling such as `ctrl+u`, `ctrl+a`, `ctrl+e`, `alt+b`, or
    /// `alt+f` into a `KoreKeyEvent` for `pane.send_key`.
    static func keyEvent(forSpelling spelling: String) -> KoreKeyEvent? {
        guard let chord = KoreKeyChord(spelling) else { return nil }
        var mods: KoreKeyModifiers = []
        if chord.modifiers.contains(.ctrl) { mods.insert(.control) }
        if chord.modifiers.contains(.alt) { mods.insert(.option) }
        if chord.modifiers.contains(.shift) { mods.insert(.shift) }
        if chord.modifiers.contains(.cmd) { mods.insert(.command) }
        let key: KoreTerminalCore.KorePhysicalKey
        var text = ""
        switch chord.key {
        case .character(let c):
            guard let p = KoreTerminalCore.KorePhysicalKey.allCases.first(where: {
                physicalKey($0).flatMap { usCharacters[$0] } == c
            }) else { return nil }
            key = p
            text = String(c)
        case .physical(let p):
            guard let t = KoreTerminalCore.KorePhysicalKey.allCases.first(where: { physicalKey($0) == p }) else { return nil }
            key = t
            text = usCharacters[p].map(String.init) ?? ""
        case .function(let n):
            guard let t = KoreTerminalCore.KorePhysicalKey.allCases.first(where: { String(describing: $0) == "f\(n)" }) else { return nil }
            key = t
        case .named(let n):
            let map: [KoreNamedKey: KoreTerminalCore.KorePhysicalKey] = [
                .enter: .enter, .esc: .escape, .tab: .tab, .space: .space, .backspace: .backspace,
                .delete: .delete, .insert: .insert, .home: .home, .end: .end, .pageup: .pageUp,
                .pagedown: .pageDown, .up: .arrowUp, .down: .arrowDown, .left: .arrowLeft, .right: .arrowRight,
            ]
            guard let t = map[n] else { return nil }
            key = t
            if n == .space { text = " " }
        }
        if mods.contains(.shift), text.count == 1 { text = text.uppercased() }
        return KoreKeyEvent(action: .press, key: key, modifiers: mods,
                            consumedModifiers: mods.intersection(.shift), text: text)
    }
}

/// Runs Rex's `KoreWorkbench` action catalog and keymap on iOS / iPadOS for hardware keyboard
/// shortcuts and the iPadOS menu bar, with per-scene window dispatch.
@MainActor
final class IOSWorkspaceActions: ObservableObject {
    static let shared = IOSWorkspaceActions()

    let catalog = KoreActionCatalog.rexMac
    @Published private(set) var keymap: KoreKeymap
    @Published private(set) var pending: KoreSequencePending?
    @Published private(set) var activeMode: String?

    weak var model: WorkspaceModel?

    private struct WeakShell {
        weak var shell: IOSSceneShellState?
    }

    private var shells: [WeakShell] = []
    private var router: KoreKeyRouter
    private var pendingTimer: Timer?
    private var routingScene: UIWindowScene?
    private var lastRouterExecution: (canonical: KoreActionInvocation, uptime: TimeInterval)?
    private var creatingBlock = false

    static let sequenceTimeout: TimeInterval = 2

    init() {
        let map = (try? KoreKeymap()) ?? (try! KoreKeymap(defaults: [], actions: nil))
        keymap = map
        router = KoreKeyRouter(keymap: map, sequenceTimeout: Self.sequenceTimeout)
        router.isAvailable = { invocation in
            MainActor.assumeIsolated { IOSWorkspaceActions.shared.canPerform(invocation) }
        }
    }

    func install(model: WorkspaceModel) {
        self.model = model
    }

    func register(_ shell: IOSSceneShellState) {
        shells.removeAll { $0.shell == nil || $0.shell === shell }
        shells.append(WeakShell(shell: shell))
    }

    func shell(for scene: UIWindowScene? = nil) -> IOSSceneShellState? {
        shells.removeAll { $0.shell == nil }
        let live = shells.compactMap(\.shell)
        if let targetScene = scene ?? routingScene,
           let matched = live.first(where: { $0.windowScene === targetScene }) {
            return matched
        }
        if let keyShell = live.first(where: { $0.window?.isKeyWindow == true }) {
            return keyShell
        }
        if let activeShell = live.first(where: { $0.windowScene?.activationState == .foregroundActive }) {
            return activeShell
        }
        return live.last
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

    func shortcutLabel(_ action: String, _ args: IOSActionArgs? = nil) -> String? {
        guard let keys = keymap.effectiveKeys(for: action, args: args).first else { return nil }
        let label = keys.keys.compactMap { $0.chord.map(KoreIOSKeyChord.glyphs) }.joined(separator: " ")
        return label.isEmpty ? nil : label
    }

    /// Routes every hardware keyboard press through `KoreKeyRouter` (not only Cmd chords).
    /// Returns `true` when the keymap consumed the key so it is not forwarded to the PTY.
    func handleHardwareKey(_ key: UIKey, in scene: UIWindowScene? = nil, isRepeat: Bool = false) -> Bool {
        guard let press = KoreIOSKeyChord.press(for: key, isRepeat: isRepeat) else { return false }
        let previousScene = routingScene
        routingScene = scene
        defer {
            routingScene = previousScene
            syncRouterState()
        }

        let now = ProcessInfo.processInfo.systemUptime
        let route = router.route(press, now: now)
        switch route {
        case .forward:
            return false
        case .swallowed:
            return true
        case .pending:
            schedulePendingTimeout()
            return true
        case .perform(let perform):
            let canonical = catalog.canonical(perform.invocation)
            lastRouterExecution = (canonical, now)
            execute(perform.invocation, in: scene)
            return true
        }
    }

    func perform(_ action: String, _ args: IOSActionArgs? = nil) {
        let invocation = KoreActionInvocation(action: action, args: args)
        let canonical = catalog.canonical(invocation)
        let now = ProcessInfo.processInfo.systemUptime
        // Guard against UIKit firing a menu shortcut immediately after `pressesBegan`
        // already routed and executed the same chord.
        if let last = lastRouterExecution, last.canonical == canonical, now - last.uptime < 0.15 {
            lastRouterExecution = nil
            return
        }
        router.perform(invocation)
        syncRouterState()
        execute(invocation, in: nil)
    }

    private func schedulePendingTimeout() {
        pendingTimer?.invalidate()
        guard let deadline = router.pendingDeadline else { return }
        let delay = max(0, deadline - ProcessInfo.processInfo.systemUptime)
        pendingTimer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { _ in
            MainActor.assumeIsolated {
                let actions = IOSWorkspaceActions.shared
                actions.router.expirePending(now: ProcessInfo.processInfo.systemUptime)
                actions.syncRouterState()
            }
        }
    }

    private func syncRouterState() {
        if pending != router.pending { pending = router.pending }
        if activeMode != router.activeMode { activeMode = router.activeMode }
    }

    func canPerform(_ invocation: KoreActionInvocation) -> Bool {
        let action = catalog.canonical(invocation).action
        let connected = model?.connected == true
        let hasPane = connected && model?.selectedBlock != nil
        let targetShell = shell()
        switch action {
        case "pane.split", "pane.close", "pane.zoom", "pane.focus", "pane.focus_next", "pane.focus_previous",
             "pane.move", "pane.send_key", "pane.select_all", "pane.copy", "pane.paste",
             "client.scroll.top", "client.scroll.bottom", "client.scroll.page_up", "client.scroll.page_down",
             "client.scroll.lines", "client.tab.close", "client.tab.unread":
            return hasPane
        case "client.tab.new", "session.new", "session.refresh", "client.tab.next", "client.tab.previous",
             "client.tab.goto", "client.host.disconnect":
            return connected
        case "session.undo_close":
            return connected && model?.undoCloseEntries.isEmpty == false
        case "client.sidebar.toggle":
            return targetShell?.supportsSidebar == true
        case "client.settings", "client.host.connect":
            return targetShell != nil
        case "client.font.increase", "client.font.decrease", "client.font.reset",
             "client.version.copy",
             "client.mode.enter", "client.mode.exit", "client.mode.exit_all", "client.key.forward":
            return true
        default:
            return false
        }
    }

    private func execute(_ invocation: KoreActionInvocation, in scene: UIWindowScene?) {
        let resolved = catalog.canonical(invocation)
        let args = resolved.args
        let targetShell = shell(for: scene)

        // Actions that don't require a connected model.
        switch resolved.action {
        case "client.sidebar.toggle":
            targetShell?.toggleSidebar()
            return
        case "client.settings":
            targetShell?.openSettings()
            return
        case "client.host.connect":
            targetShell?.openConnect()
            return
        case "client.font.increase":
            targetShell?.fontSizeOffset += 1
            return
        case "client.font.decrease":
            targetShell?.fontSizeOffset -= 1
            return
        case "client.font.reset":
            targetShell?.fontSizeOffset = 0
            return
        case "client.version.copy":
            let info = Bundle.main.infoDictionary
            let short = info?["CFBundleShortVersionString"] as? String ?? "?"
            let build = info?["CFBundleVersion"] as? String ?? "?"
            UIPasteboard.general.string = "Kore \(short) (\(build))"
            return
        case "client.mode.enter", "client.mode.exit", "client.mode.exit_all", "client.key.forward":
            return // The router maintains mode state.
        default:
            break
        }

        guard canPerform(invocation), let model else { return }
        let selected = model.selectedBlock

        switch resolved.action {
        case "pane.split":
            guard let id = selected else { return }
            let rawDir = args?["direction"]?.stringValue ?? "auto"
            let direction = rawDir == "auto" ? longerSide(of: id) : rawDir
            Task {
                await model.split(block: id, direction: direction)
                if let created = model.selectedBlock {
                    selectBlockAndSession(created, in: model, shell: targetShell)
                }
            }
        case "pane.close", "client.tab.close":
            if let id = selected { Task { await model.closeBlock(id) } }
        case "pane.zoom":
            if let id = selected { Task { await model.zoom(block: id) } }
        case "pane.focus":
            guard let dir = args?["direction"]?.stringValue.flatMap(KoreFocusDirection.init(rawValue:)),
                  let window = focusWindow,
                  let target = KoreFocusNavigation.neighbor(dir, in: window, wrap: args?["wrap"]?.boolValue ?? true)
            else { return }
            selectBlockAndSession(target, in: model, shell: targetShell)
        case "pane.focus_next", "pane.focus_previous":
            guard let window = focusWindow else { return }
            let next = resolved.action == "pane.focus_next"
                ? KoreFocusNavigation.nextPane(in: window, wrap: true)
                : KoreFocusNavigation.previousPane(in: window, wrap: true)
            if let next { selectBlockAndSession(next, in: model, shell: targetShell) }
        case "pane.move":
            guard let id = selected, let raw = args?["direction"]?.stringValue,
                  let direction = KoreFocusDirection(rawValue: raw), let window = focusWindow,
                  let target = KoreFocusNavigation.neighbor(direction, in: window, wrap: false) else { return }
            Task { await model.moveBlock(id, beside: target, direction: raw) }
        case "pane.send_key":
            if let id = selected, let key = args?["key"]?.stringValue,
               let event = KoreIOSKeyChord.keyEvent(forSpelling: key) {
                if event.modifiers.contains(.option), !KoreOptionAsAlt.effective().treatsOptionAsAlt(event.modifiers) {
                    let modeBits = model.terminalPanes[id]?.viewport.modeBits ?? 0
                    let encoder = KoreKeyEncoder(options: KoreKeyEncoderOptions(modeBits: modeBits), optionAsAlt: .both)
                    let bytes = encoder.encode(event)
                    if !bytes.isEmpty {
                        model.sendTerminalInput(blockID: id, bytes: bytes)
                    }
                } else {
                    model.sendTerminalKey(blockID: id, event)
                }
            }
        case "client.tab.new", "session.new":
            guard !creatingBlock else { return }
            creatingBlock = true
            Task {
                defer { creatingBlock = false }
                await model.createBlock()
                if let created = model.selectedBlock {
                    selectBlockAndSession(created, in: model, shell: targetShell)
                }
            }
        case "client.tab.next", "client.tab.previous":
            let order = model.tabOrder
            guard !order.isEmpty else { return }
            let index = selected.flatMap(order.firstIndex(of:)) ?? 0
            let step = resolved.action == "client.tab.next" ? 1 : order.count - 1
            selectBlockAndSession(order[(index + step) % order.count], in: model, shell: targetShell)
        case "client.tab.goto":
            let order = model.tabOrder
            guard let index = args?["index"]?.numberValue.map({ Int($0) }), !order.isEmpty else { return }
            if index == -1 {
                selectBlockAndSession(order[order.count - 1], in: model, shell: targetShell)
            } else if (1...order.count).contains(index) {
                selectBlockAndSession(order[index - 1], in: model, shell: targetShell)
            }
        case "client.tab.unread":
            if let id = selected, let block = model.block(id) {
                IOSUnreadTracker.shared.toggleUnread(block: block)
            }
        case "session.refresh":
            Task { await model.refresh() }
        case "session.undo_close":
            if let entry = model.undoCloseEntries.first {
                Task {
                    await model.restoreUndoClose(entry)
                    if let restored = model.selectedBlock {
                        selectBlockAndSession(restored, in: model, shell: targetShell)
                    }
                }
            }
        case "client.host.disconnect":
            IOSConnectionKeychain.clear()
            model.disconnect()
        case "client.scroll.top":
            if let id = selected { model.scrollTerminal(blockID: id, lines: Int(Int32.max)) }
        case "client.scroll.bottom":
            if let id = selected { model.scrollTerminalToBottom(blockID: id) }
        case "client.scroll.page_up":
            if let id = selected { model.scrollTerminal(blockID: id, lines: pageRows(id)) }
        case "client.scroll.page_down":
            if let id = selected { model.scrollTerminal(blockID: id, lines: -pageRows(id)) }
        case "client.scroll.lines":
            if let id = selected, let count = args?["count"]?.numberValue {
                model.scrollTerminal(blockID: id, lines: -Int(count))
            }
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

    private func selectBlockAndSession(_ blockID: String, in model: WorkspaceModel, shell: IOSSceneShellState?) {
        if let sid = model.block(blockID)?.sessionID, sid != model.selectedSession {
            model.select(session: sid)
        }
        model.select(block: blockID)
        shell?.activeBlockID = blockID
        if let block = model.block(blockID) {
            IOSUnreadTracker.shared.markViewed(block: block)
        }
        IOSTerminalFocusCoordinator.shared.requestFocusOnActivePane(in: shell?.window)
    }

    private var focusWindow: KoreWindowView? {
        guard var window = model?.objectModel?.view.windows.first else { return nil }
        if let selected = model?.selectedBlock { window.focusedBlockID = selected }
        return window
    }

    private func longerSide(of id: String) -> String {
        guard let viewport = model?.terminalPanes[id]?.viewport, viewport.rows > 0 else { return "right" }
        return viewport.cols >= viewport.rows * 2 ? "right" : "down"
    }

    private func pageRows(_ id: String) -> Int {
        max(1, (model?.terminalPanes[id]?.viewport.rows ?? 24) - 1)
    }
}

/// Native iPadOS 26 menu bar commands driven by `KoreWorkbench` (spec §2.4 / S8).
///
/// Chords owned by `KoreKeyRouter` do NOT register `.keyboardShortcut(...)` here, so UIKit
/// never intercepts or double-fires them ahead of `TerminalInputUIView.pressesBegan` (Finding 7).
/// Instead, the chord glyphs are displayed cleanly in the menu item title, while menu taps
/// invoke `actions.perform(...)`.
struct IOSWorkspaceCommands: Commands {
    @ObservedObject var actions: IOSWorkspaceActions
    @ObservedObject var model: WorkspaceModel

    var body: some Commands {
        CommandGroup(replacing: .appSettings) {
            item("client.settings", attachShortcut: true)
        }
        CommandGroup(replacing: .newItem) {
            item("client.tab.new")
            item("session.new")
            Divider()
            item("client.host.connect", attachShortcut: true)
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
            Menu("Text Size") {
                item("client.font.increase")
                item("client.font.decrease")
                item("client.font.reset")
            }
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
            Divider()
            item("client.tab.unread")
        }
        CommandMenu("Pane") {
            item("pane.split.auto")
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
            item("pane.move.left")
            item("pane.move.right")
            item("pane.move.up")
            item("pane.move.down")
            Divider()
            item("pane.zoom")
            item("pane.close")
        }
    }

    @ViewBuilder
    private func item(
        _ action: String,
        _ args: [String: IOSActionArgs]? = nil,
        title: String? = nil,
        attachShortcut: Bool = false
    ) -> some View {
        let value = args.map(IOSActionArgs.object)
        let invocation = KoreActionInvocation(action: action, args: value)
        let baseTitle = title ?? actions.title(action)
        if attachShortcut, let shortcut = actions.shortcut(action, value) {
            Button(baseTitle) { actions.perform(action, value) }
                .keyboardShortcut(shortcut)
                .disabled(!actions.canPerform(invocation))
        } else {
            let label = actions.shortcutLabel(action, value).map { "\(baseTitle) (\($0))" } ?? baseTitle
            Button(label) { actions.perform(action, value) }
                .disabled(!actions.canPerform(invocation))
        }
    }
}

/// Compact floating HUD shown only when a key sequence is pending or a user keymap mode is active.
struct IOSKeyRouterHintPill: View {
    @ObservedObject private var actions = IOSWorkspaceActions.shared

    var body: some View {
        if let text = hintText {
            Text(text)
                .font(.caption.monospaced().weight(.medium))
                .foregroundStyle(.white)
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .koreGlassSurface(.regular, in: .capsule)
                .environment(\.colorScheme, .dark)
                .allowsHitTesting(false)
        }
    }

    private var hintText: String? {
        if let pending = actions.pending {
            let prefix = pending.prefix.map(KoreIOSKeyChord.glyphs).joined(separator: " ")
            return prefix.isEmpty ? "Sequence…" : "\(prefix) …"
        }
        if let mode = actions.activeMode {
            return "Mode: \(mode)"
        }
        return nil
    }
}
#endif
