#if os(macOS)
import AppKit
import Combine
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreWorkbench

/// Binding arguments (KoreProtocol has its own `KoreJSONValue` for wire
/// payloads).
typealias ActionArgs = KoreWorkbench.KoreJSONValue

/// Runs Rex's client actions (`pane.split.right`, `client.tab.new`, ...)
/// against the workspace, and routes keys through the layered keymap
/// before they reach the terminal, in the order of Rex's `KeyRouter`: the
/// active mode, a pending sequence, the keymap, then the terminal.
///
/// One registry drives the keyboard, the menu bar and the command palette,
/// as in Rex, so a menu always shows the live shortcut and a key and its
/// menu item always do the same thing.
@MainActor
final class WorkspaceActions: ObservableObject {
    static let shared = WorkspaceActions()

    let catalog = KoreActionCatalog.rexMac
    @Published private(set) var keymap: KoreKeymap
    /// The sequence waiting for its next key, for the which-key hints.
    @Published private(set) var pending: KoreSequencePending?
    @Published private(set) var activeMode: String?
    /// What building the keymap reported (Rex: `ConfigDiagnosticNotices`).
    @Published private(set) var diagnostics: [KoreKeymapDiagnostic] = []
    /// User-recorded shortcut overrides keyed by action name (`"cmd+shift+k"`).
    @Published private(set) var userOverrides: [String: String] = [:]

    private static let overridesDefaultsKey = "kore.keymap.userOverrides.v1"

    weak var model: WorkspaceModel?
    /// Opens another workspace window (SwiftUI's `openWindow`).
    var openWindow: (() -> Void)?
    private var shells: [WeakShell] = []
    private var router: KoreKeyRouter
    private var monitor: Any?
    private var pendingTimer: Timer?

    /// How long a sequence waits for its next key. Rex keeps waiting; Kore
    /// gives up so a stray prefix can't hold the keyboard.
    static let sequenceTimeout: TimeInterval = 2

    init() {
        let saved = UserDefaults.standard.dictionary(forKey: Self.overridesDefaultsKey) as? [String: String] ?? [:]
        userOverrides = saved
        let map = Self.buildKeymap(overrides: saved)
        keymap = map
        diagnostics = map.diagnostics
        router = KoreKeyRouter(keymap: map, sequenceTimeout: Self.sequenceTimeout)
        router.isAvailable = { invocation in
            MainActor.assumeIsolated { WorkspaceActions.shared.canPerform(invocation) }
        }
    }

    private static func buildKeymap(overrides: [String: String]) -> KoreKeymap {
        var overrideBindings: [KoreBinding] = []
        var removals: [KoreKeyRemoval] = []
        let baseMap = (try? KoreKeymap()) ?? (try! KoreKeymap(defaults: [], actions: nil))
        for (action, spelling) in overrides.sorted(by: { $0.key < $1.key }) {
            for existing in baseMap.effectiveKeys(for: action) {
                removals.append(KoreKeyRemoval(keys: existing, action: action))
            }
            if !spelling.isEmpty {
                overrideBindings.append(KoreBinding(config: spelling, action: action, source: "user"))
            }
        }
        let layer = KoreKeymapLayer(name: "user-overrides", bindings: overrideBindings, removals: removals)
        return (try? KoreKeymap(defaults: [KoreDefaultKeymap.layer], overrides: [layer]))
            ?? baseMap
    }

    func setUserShortcut(_ spelling: String, forAction action: String) {
        userOverrides[action] = spelling
        persistAndRebuildKeymap()
    }

    func resetUserShortcut(forAction action: String) {
        userOverrides.removeValue(forKey: action)
        persistAndRebuildKeymap()
    }

    func resetAllUserShortcuts() {
        userOverrides.removeAll()
        persistAndRebuildKeymap()
    }

    private func persistAndRebuildKeymap() {
        UserDefaults.standard.set(userOverrides, forKey: Self.overridesDefaultsKey)
        let map = Self.buildKeymap(overrides: userOverrides)
        keymap = map
        diagnostics = map.diagnostics
        router.replaceKeymap(map)
        syncRouterState()
        objectWillChange.send()
    }

    // MARK: Windows

    private struct WeakShell { weak var shell: ShellState? }
    private var shellObservers: [ObjectIdentifier: AnyCancellable] = [:]

    func register(_ shell: ShellState) {
        shells.removeAll { $0.shell == nil || $0.shell === shell }
        shells.append(WeakShell(shell: shell))
        // The menu bar reads the sidebar and activity state for its
        // titles ("Hide Sidebar" / "Show Sidebar"); republish their changes.
        shellObservers[ObjectIdentifier(shell)] = shell.$sidebarVisible.removeDuplicates().map { _ in () }
            .merge(with: shell.$showsActivity.removeDuplicates().map { _ in () },
                   shell.$fontSizeOffset.removeDuplicates().map { _ in () },
                   shell.$findBarBlockID.removeDuplicates().map { _ in () })
            .dropFirst(4)
            .sink { [weak self] _ in DispatchQueue.main.async { self?.objectWillChange.send() } }
    }

    /// The shell of the frontmost workspace window.
    var shell: ShellState? {
        let live = shells.compactMap(\.shell)
        return live.first { $0.window?.isKeyWindow == true }
            ?? live.first { $0.window?.isMainWindow == true }
            ?? live.last
    }

    private func isWorkspaceWindow(_ window: NSWindow?) -> Bool {
        guard let window else { return false }
        return shells.contains { $0.shell?.window === window }
    }

    // MARK: Keyboard

    /// Starts routing key-down events of workspace windows.
    func install(model: WorkspaceModel) {
        self.model = model
        guard monitor == nil else { return }
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            MainActor.assumeIsolated { WorkspaceActions.shared.handle(event) ? nil : event }
        }
    }

    /// Returns true when the keymap took the key (performed it, or
    /// swallowed it for a mode or a sequence), so the terminal never sees it.
    func handle(_ event: NSEvent) -> Bool {
        guard isWorkspaceWindow(event.window), event.window?.attachedSheet == nil else { return false }
        let responder = event.window?.firstResponder
        // Text fields (the palette, the connect form) keep their keys; the
        // menus still see Command shortcuts.
        if responder is NSText { return false }
        // An input method composing owns every key until it commits.
        if let client = responder as? NSTextInputClient, client.hasMarkedText() { return false }
        guard let press = KoreMacKeyChord.press(for: event) else { return false }
        let route = router.route(press, now: ProcessInfo.processInfo.systemUptime)
        defer { syncRouterState() }
        #if DEBUG
        KoreKeyDrill.log("route \(press.chord) [\(press.physical.map(String.init(describing:)) ?? "-")] -> \(route)")
        #endif
        switch route {
        case .forward:
            return false
        case .swallowed:
            return true
        case .pending:
            schedulePendingTimeout()
            return true
        case .perform(let perform):
            execute(perform.invocation)
            return true
        }
    }

    private func schedulePendingTimeout() {
        pendingTimer?.invalidate()
        guard let deadline = router.pendingDeadline else { return }
        let delay = max(0, deadline - ProcessInfo.processInfo.systemUptime)
        pendingTimer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { _ in
            MainActor.assumeIsolated {
                let actions = WorkspaceActions.shared
                actions.router.expirePending(now: ProcessInfo.processInfo.systemUptime)
                actions.syncRouterState()
            }
        }
    }

    private func syncRouterState() {
        if pending != router.pending { pending = router.pending }
        if activeMode != router.activeMode { activeMode = router.activeMode }
    }

    // MARK: Menus and the palette

    /// The live shortcut of an action, for a menu item. Sequences and keys
    /// a menu can't show have none.
    func shortcut(_ action: String, _ args: ActionArgs? = nil) -> KeyboardShortcut? {
        for keys in keymap.effectiveKeys(for: action, args: args) where !keys.isSequence {
            if let chord = keys.keys.first?.chord, let shortcut = KoreMacKeyChord.keyboardShortcut(chord) {
                return shortcut
            }
        }
        return nil
    }

    /// The live keys of an action as glyphs (`⇧⌘D`, `⌃A C`), best first.
    func shortcutLabel(_ action: String, _ args: ActionArgs? = nil) -> String? {
        guard let keys = keymap.effectiveKeys(for: action, args: args).first else { return nil }
        return keys.keys.compactMap { $0.chord.map(KoreMacKeyChord.glyphs) }.joined(separator: " ")
    }

    func title(_ action: String) -> String { catalog[action]?.title ?? action }

    /// Runs an action from a menu item or the palette.
    func perform(_ action: String, _ args: ActionArgs? = nil) {
        let invocation = KoreActionInvocation(action: action, args: args)
        router.perform(invocation)
        syncRouterState()
        execute(invocation)
    }

    // MARK: Availability

    /// Whether the workspace can run an action now. A key whose top
    /// binding can't run falls to the binding below it (Rex's `cmd+w` is
    /// `pane.close` with a pane and `client.close` without one).
    func canPerform(_ invocation: KoreActionInvocation) -> Bool {
        let action = catalog.canonical(invocation).action
        let connected = model?.connected == true
        let pane = connected && model?.selectedBlock != nil
        switch action {
        case "pane.split", "pane.close", "pane.zoom", "pane.focus", "pane.focus_next", "pane.focus_previous",
             "pane.send_key", "pane.select_all", "pane.copy", "pane.paste",
             "client.scroll.top", "client.scroll.bottom", "client.scroll.page_up", "client.scroll.page_down",
             "client.scroll.lines":
            return pane
        case "pane.move":
            // Rex disables Move Pane while the tab has one pane.
            return pane && (model?.selectedWindowPaneCount ?? 0) >= 2
        case "pane.float":
            let isFloating = model?.selectedBlock.flatMap { model?.block($0)?.layerKind } == .floating
            return pane && (isFloating || (model?.selectedWindowPaneCount ?? 0) >= 2)
        case "pane.new_floating":
            return connected && model?.selectedSession != nil
        case "pane.minimize_floating", "pane.minimize_all_floating", "pane.lower_floating":
            return connected && (model?.selectedWindow?.layers.contains(where: { $0.kind == .floating }) == true)
        case "pane.reset":
            return pane
        case "session.undo_close", "client.undo_close":
            return connected
        case "focus_history.reverse", "client.navigation.back":
            return connected
        case "client.navigation.forward":
            return connected && model?.canNavigateForward == true
        case "client.tab.close", "client.tab.move.backward", "client.tab.move.forward",
             "client.tab.mute", "client.tab.unread":
            return connected && model?.selectedTab != nil
        case "client.tab.close_others":
            guard connected, let tab = model?.selectedTab else { return false }
            return (model?.windows(in: tab.sessionID).count ?? 0) > 1
        case "client.tab.move_to_new_window":
            return connected && model?.selectedTab != nil && openWindow != nil
        case "client.tab.move_to_previous_session", "client.tab.move_to_next_session":
            return connected && model?.selectedTab != nil && (model?.sessions.count ?? 0) > 1
        case "client.theme.change":
            return true
        case "pane.rename", "pane.insert_path", "client.find.open":
            return pane
        case "client.find.next", "client.find.previous":
            return pane && shell?.findBarBlockID != nil
        case "client.tab.rename", "session.rename":
            return connected && model?.selectedSession != nil
        case "client.close":
            return !pane
        case "client.tab.new", "session.new", "session.refresh", "client.tab.next", "client.tab.previous",
             "client.tab.goto", "client.host.disconnect", "session.switch",
             "kore.overview.toggle", "kore.files.open", "kore.browser.open", "kore.session.share":
            return connected
        case "kore.hosts.center":
            return true
        case "session.close":
            return connected && model?.selectedSession != nil
        case "session.next", "session.previous":
            return connected && (model?.sessions.count ?? 0) > 1
        case "client.host.add", "client.debug.copy", "client.diagnostics":
            return true
        case "client.sidebar.toggle", "client.sidebar.activity.toggle", "client.palette.toggle",
             "client.settings", "client.window.close", "client.window.fullscreen.toggle",
             "client.font.increase", "client.font.decrease", "client.host.connect",
             "client.version.copy", "client.mode.enter", "client.mode.exit", "client.mode.exit_all",
             "client.key.forward":
            return true
        case "client.font.reset":
            return (shell?.fontSizeOffset ?? 0) != 0
        case "client.window.new":
            return openWindow != nil
        default:
            return action.hasPrefix("client.setting.")
        }
    }

    // MARK: Performing

    private func execute(_ invocation: KoreActionInvocation) {
        guard canPerform(invocation), let model else { return }
        let resolved = catalog.canonical(invocation)
        let args = resolved.args
        let selected = model.selectedBlock
        let shell = self.shell
        switch resolved.action {
        case "pane.split":
            guard let id = selected else { return }
            var direction = args?["direction"]?.stringValue ?? "right"
            if direction == "auto" { direction = longerSide(of: id) }
            Task { await model.split(block: id, direction: direction) }
        case "pane.close":
            // A menu's Close in another window (Settings) closes that window.
            if let key = NSApp.keyWindow, !isWorkspaceWindow(key) { key.performClose(nil); return }
            if let id = selected { Task { await model.closeBlock(id) } }
        case "client.tab.close":
            if let key = NSApp.keyWindow, !isWorkspaceWindow(key) { key.performClose(nil); return }
            if let tab = model.selectedTab { Task { await model.closeTab(tab) } }
        case "client.tab.move.backward", "client.tab.move.forward":
            if let tab = model.selectedTab { model.moveTab(tab, by: resolved.action == "client.tab.move.forward" ? 1 : -1) }
        case "client.tab.mute":
            if let tab = model.selectedTab { model.toggleMute(tab: tab) }
        case "client.tab.unread":
            if let tab = model.selectedTab { model.toggleUnread(tab: tab) }
        case "client.tab.close_others":
            if let tab = model.selectedTab { Task { await model.closeOtherTabs(except: tab) } }
        case "client.tab.move_to_new_window":
            if let tab = model.selectedTab {
                Task {
                    await model.newSession()
                    if let newSessionID = model.selectedSession, newSessionID != tab.sessionID {
                        model.moveTab(tab, to: newSessionID)
                    }
                    openWindow?()
                }
            }
        case "client.tab.move_to_previous_session":
            if let tab = model.selectedTab { model.moveTabToAdjacentSession(tab, step: -1) }
        case "client.tab.move_to_next_session":
            if let tab = model.selectedTab { model.moveTabToAdjacentSession(tab, step: 1) }
        case "client.theme.change":
            KoreSettingsWindowController.shared.show(tab: .themes)
        case "pane.float":
            if let id = selected { Task { await model.toggleFloat(block: id) } }
        case "pane.new_floating":
            Task { await model.newFloatingLayer() }
        case "pane.minimize_floating":
            Task { await model.toggleMinimizeFloating(block: selected) }
        case "pane.minimize_all_floating":
            Task { await model.toggleMinimizeAllFloating() }
        case "pane.lower_floating":
            Task { await model.lowerFloating(block: selected) }
        case "pane.reset":
            if let id = selected { Task { await model.resetTerminal(block: id) } }
        case "session.undo_close", "client.undo_close":
            Task { _ = await model.undoClose() }
        case "focus_history.reverse", "client.navigation.back":
            Task { await model.navigateFocusBack() }
        case "client.navigation.forward":
            model.navigateFocusForward()
        case "client.close", "client.window.close":
            (NSApp.keyWindow ?? shell?.window)?.performClose(nil)
        case "pane.zoom":
            if let id = selected { Task { await model.zoom(block: id) } }
        case "pane.focus":
            guard let direction = args?["direction"]?.stringValue.flatMap(KoreFocusDirection.init(rawValue:)),
                  let window = focusWindow,
                  let target = KoreFocusNavigation.neighbor(direction, in: window, wrap: args?["wrap"]?.boolValue ?? true)
            else { return }
            model.select(block: target)
        case "pane.focus_next", "pane.focus_previous":
            guard let window = focusWindow else { return }
            let next = resolved.action == "pane.focus_next"
                ? KoreFocusNavigation.nextPane(in: window, wrap: true)
                : KoreFocusNavigation.previousPane(in: window, wrap: true)
            if let next { model.select(block: next) }
        case "pane.move":
            guard let id = selected, let raw = args?["direction"]?.stringValue,
                  let direction = KoreFocusDirection(rawValue: raw), let window = focusWindow,
                  let target = KoreFocusNavigation.neighbor(direction, in: window, wrap: false) else { return }
            Task { await model.moveBlock(id, beside: target, direction: raw) }
        case "client.tab.new":
            Task { await model.newTab() }
        case "session.new":
            Task { await model.newSession() }
        case "client.tab.next", "client.tab.previous":
            let order = model.tabOrder
            guard !order.isEmpty else { return }
            let index = model.selectedTab.flatMap(order.firstIndex(of:)) ?? 0
            let step = resolved.action == "client.tab.next" ? 1 : order.count - 1
            model.select(tab: order[(index + step) % order.count])
        case "client.tab.goto":
            let order = model.tabOrder
            guard let index = args?["index"]?.numberValue.map({ Int($0) }), !order.isEmpty else { return }
            if index == -1 {
                model.select(tab: order[order.count - 1])
            } else if (1...order.count).contains(index) {
                model.select(tab: order[index - 1])
            }
        case "session.refresh":
            Task { await model.refresh() }
        case "client.sidebar.toggle":
            shell?.toggleSidebar()
        case "client.sidebar.activity.toggle":
            shell?.showsActivity.toggle()
        case "client.palette.toggle":
            presentPalette(.commands, toggle: true)
        case "session.switch":
            presentPalette(.sessions, toggle: true)
        case "client.host.add":
            presentPalette(.address)
        case "pane.rename":
            if let id = selected { presentRename(blockID: id) }
        case "client.tab.rename":
            if let tab = model.selectedTab { presentPalette(.rename(.tab(tab))) }
        case "session.rename":
            if let session = model.selectedSession { presentPalette(.rename(.session(session))) }
        case "session.close":
            guard let session = model.selectedSession else { return }
            Task { await model.closeSession(session) }
        case "session.next", "session.previous":
            let sessions = model.sessions
            guard !sessions.isEmpty else { return }
            let index = model.selectedSession.flatMap(sessions.firstIndex(of:)) ?? 0
            let step = resolved.action == "session.next" ? 1 : sessions.count - 1
            switchSession(to: sessions[(index + step) % sessions.count])
        case "pane.insert_path":
            if let id = selected { insertPath(into: id) }
        case "client.find.open":
            if let id = selected { shell?.openFind(for: id, in: model) }
        case "client.find.next":
            shell?.findNext(in: model)
        case "client.find.previous":
            shell?.findPrevious(in: model)
        case "client.debug.copy":
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(debugInfo(model), forType: .string)
        case "client.diagnostics":
            KoreSettingsWindowController.shared.show(tab: .developer)
        case "client.settings":
            KoreSettingsWindowController.shared.show()
        case "client.window.new":
            openWindow?()
        case "client.window.fullscreen.toggle":
            (shell?.window ?? NSApp.keyWindow)?.toggleFullScreen(nil)
        case "client.font.increase":
            shell?.fontSizeOffset += 1
        case "client.font.decrease":
            shell?.fontSizeOffset -= 1
        case "client.font.reset":
            shell?.fontSizeOffset = 0
        case "client.host.connect":
            shell?.addHost()
        case "kore.overview.toggle":
            if let shell {
                shell.mainView = shell.mainView == .overview ? .workspace : .overview
            }
        case "kore.files.open":
            let cwd = selected.flatMap { PaneTitle.cwd(model.block($0)) }
            shell?.openFiles(path: cwd, in: model)
        case "kore.browser.open":
            shell?.openBrowser(in: model)
        case "kore.hosts.center":
            shell?.openHostsCenter(tab: .hosts)
        case "kore.session.share":
            let sid = model.selectedSession ?? model.sessions.first
            let bid = selected
            let label = bid.flatMap { PaneTitle.headerTitle(model.block($0), fallback: "") }
            shell?.openShare(sessionID: sid, blockID: bid, title: label?.isEmpty == false ? label : nil)
        case "client.host.disconnect":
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
            // Rex counts down the screen; the terminal counts back in time.
            if let id = selected, let count = args?["count"]?.numberValue {
                model.scrollTerminal(blockID: id, lines: -Int(count))
            }
        case "pane.send_key":
            if let id = selected, let key = args?["key"]?.stringValue,
               let event = KoreMacKeyChord.keyEvent(forSpelling: key) {
                model.sendTerminalKey(blockID: id, event)
            }
        case "pane.select_all":
            if let id = selected { model.selectAllTerminal(blockID: id) }
        case "pane.copy":
            if let id = selected, let text = model.terminalSelectedText(blockID: id) {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
            }
        case "pane.paste":
            if let id = selected, let text = NSPasteboard.general.string(forType: .string) {
                model.sendTerminalPaste(blockID: id, text)
            }
        case "client.version.copy":
            let info = Bundle.main.infoDictionary
            let short = info?["CFBundleShortVersionString"] as? String ?? "?"
            let build = info?["CFBundleVersion"] as? String ?? "?"
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString("Kore \(short) (\(build))", forType: .string)
        case "client.mode.enter", "client.mode.exit", "client.mode.exit_all", "client.key.forward":
            break // The router keeps the mode state.
        default:
            if resolved.action.hasPrefix("client.setting.") {
                let object = args?.objectValue?.mapValues(\.foundationValue) ?? [:]
                _ = try? KoreSettingsWindowController.shared.store.perform(action: resolved.action, args: object)
            }
        }
    }

    // MARK: Palette panel (entry points for the rest of the shell)

    /// Opens Rex's palette panel over the frontmost workspace window:
    /// `.commands` (⇧⌘P), `.sessions` (⌘K), `.address` (Add Remote Host).
    /// With `toggle`, a second call with the same mode closes it.
    func presentPalette(_ mode: PaletteMode, toggle: Bool = false) {
        let window = shell?.window
        if toggle {
            PalettePanelController.shared.toggle(mode, over: window)
        } else {
            PalettePanelController.shared.present(mode, over: window)
        }
    }

    /// Rex's Rename Pane palette for a block: typing a title and Return
    /// sets its label (`session.set_block_label`); the "Restore Default
    /// Title" row sets an empty one, which restores the default.
    func presentRename(blockID: String) {
        presentPalette(.rename(.pane(blockID: blockID)))
    }

    /// Change Session: shows the session in the window, focusing its first
    /// pane.
    func switchSession(to session: String) {
        guard let model, model.sessions.contains(session) else { return }
        model.select(session: session)
    }

    /// Insert Path…: picks files or folders and types their paths, quoted
    /// for the shell, into the pane.
    private func insertPath(into id: String) {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = true
        panel.prompt = "Insert"
        let window = shell?.window
        let insert: (NSApplication.ModalResponse) -> Void = { [weak self] response in
            guard response == .OK, !panel.urls.isEmpty else { return }
            let text = panel.urls.map { Self.shellQuoted($0.path) }.joined(separator: " ")
            self?.model?.sendTerminalText(blockID: id, text)
        }
        if let window { panel.beginSheetModal(for: window, completionHandler: insert) } else { insert(panel.runModal()) }
    }

    static func shellQuoted(_ path: String) -> String {
        let safe = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "/._-+,:@%~="))
        if !path.isEmpty, path.unicodeScalars.allSatisfy(safe.contains) { return path }
        return "'" + path.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    /// Copy Debug Info: the version, the system and the connection, never
    /// the token.
    private func debugInfo(_ model: WorkspaceModel) -> String {
        let info = Bundle.main.infoDictionary
        let short = info?["CFBundleShortVersionString"] as? String ?? "?"
        let build = info?["CFBundleVersion"] as? String ?? "?"
        var lines = ["Kore \(short) (\(build))",
                     "macOS \(ProcessInfo.processInfo.operatingSystemVersionString)"]
        if model.connected, let url = URL(string: model.address) {
            var parts = URLComponents(url: url, resolvingAgainstBaseURL: false)
            parts?.user = nil; parts?.password = nil; parts?.query = nil
            lines.append("Server: \(parts?.string ?? "?") (\(model.host?.version ?? "?"))")
            lines.append("Sessions: \(model.sessions.count), tabs: \(model.tabOrder.count)")
            lines.append("Terminal stream: \(model.terminalState)")
        } else {
            lines.append("Server: not connected")
        }
        return lines.joined(separator: "\n")
    }

    // MARK: Helpers

    /// The window with the client's focus, which leads the server's while
    /// a focus change is on its way.
    private var focusWindow: KoreWindowView? {
        guard var window = model?.selectedWindow else { return nil }
        if let selected = model?.selectedBlock { window.focusedBlockID = selected }
        return window
    }

    /// `pane.split.auto` "splits the pane along its longer side".
    private func longerSide(of id: String) -> String {
        guard let viewport = model?.terminalPanes[id]?.viewport, viewport.rows > 0 else { return "right" }
        // A cell is about twice as tall as it is wide.
        return viewport.cols >= viewport.rows * 2 ? "right" : "down"
    }

    private func pageRows(_ id: String) -> Int {
        max(1, (model?.terminalPanes[id]?.viewport.rows ?? 24) - 1)
    }
}

extension KoreWorkbench.KoreJSONValue {
    /// The value as JSONSerialization would decode it, for the Settings
    /// store's untyped action arguments.
    var foundationValue: Any {
        switch self {
        case .null: return NSNull()
        case .bool(let b): return b
        case .integer(let i): return i
        case .number(let d): return d
        case .string(let s): return s
        case .array(let a): return a.map(\.foundationValue)
        case .object(let o): return o.mapValues(\.foundationValue)
        }
    }
}
#endif
