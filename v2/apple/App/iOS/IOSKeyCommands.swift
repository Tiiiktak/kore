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
/// 1. Multiple iPad windows have independent pane selection, sidebar visibility, sticky Ctrl,
///    and shortcut dispatch (Findings 8, N6, N8).
/// 2. Size-class changes (Split View resize, Slide Over) preserve active pane, key row,
///    composer, sidebar visibility, and font offset (Finding 9).
/// 3. Focus tracking (`isComposerFocused`, `isSearchFocused`, `hasPresentedSheet`) ensures
///    the terminal never steals first responder from a text field (N2).
struct IOSShareSheetTarget: Identifiable, Equatable {
    let id: String
    let sessionID: String?
    let blockID: String?
    let title: String?

    init(sessionID: String? = nil, blockID: String? = nil, title: String? = nil) {
        self.id = "\(sessionID ?? "-"):\(blockID ?? "-")"
        self.sessionID = sessionID
        self.blockID = blockID
        self.title = title
    }
}

@MainActor
final class IOSSceneShellState: ObservableObject {
    enum MainView: Hashable { case workspace, overview }
    enum HomeTab: Hashable { case projects, overview }
    enum SidebarMode: String, CaseIterable, Hashable { case workspace, activity, project }

    @Published var sidebarVisible = false
    @Published var mainView: MainView = .workspace
    @Published var mobileHomeTab: HomeTab = .projects
    @Published var sidebarMode: SidebarMode = .workspace
    @Published var showConnectSheet = false
    @Published var showHostsCenterSheet = false
    @Published var hostsCenterInitialTab: HostCommandCenterTab = .hosts
    @Published var shareSheetTarget: IOSShareSheetTarget?
    @Published var showSettingsSheet = false
    @Published var showCommandPalette = false
    @Published var showSessionSwitcher = false
    @Published var showNewTerminalSheet = false
    @Published var newTerminalDefaultCwd: String? = nil
    @Published var showMobileDrawer = false
    @Published var pendingOpenConnect = false
    @Published var navigationPath: [String] = []
    @Published var activeBlockID: String?
    @Published var selectedSessionID: String?
    @Published var showKeyRowBar = false
    @Published var composerExpanded = false
    @Published var isComposerFocused = false
    @Published var isSearchFocused = false
    @Published var fontSizeOffset: Double = 0
    /// Per-pane inline Find bar state on iOS/iPadOS.
    @Published var findBarBlockID: String? = nil
    @Published var findQuery: String = ""
    @Published var findCaseSensitive: Bool = false
    @Published private(set) var findMatches: [KoreTerminalPaneRenderState.SearchMatch] = []
    @Published private(set) var findCurrentIndex: Int? = nil
    /// Whether this scene is currently showing the iPad workspace (supports sidebar toggle).
    @Published var supportsSidebar = false
    /// When the composer triggers the unsafe-paste alert, remember which block should receive
    /// Enter once the user confirms.
    var pendingEnterAfterUnsafePasteBlockID: String?

    /// Per-scene sticky Ctrl state so latching Ctrl in one window or pane is never cleared
    /// by another window or an inactive pane mounting.
    let stickyModifiers = IOSStickyModifierState()

    private(set) var lastLayoutWasPortrait: Bool?
    private var userHidSidebarInLandscape = false

    weak var window: UIWindow?
    weak var windowScene: UIWindowScene?

    var hasPresentedSheet: Bool {
        showConnectSheet || showHostsCenterSheet || shareSheetTarget != nil || showSettingsSheet || showCommandPalette || showSessionSwitcher || showNewTerminalSheet || showMobileDrawer
    }

    /// Opens a first-class polymorphic File panel inside the active Tab (split right on iPad,
    /// new tab/panel pushed onto the active stack on iPhone).
    func openFiles(path: String? = nil, in model: WorkspaceModel? = nil, asNewTab: Bool = false) {
        mainView = .workspace
        showMobileDrawer = false
        guard let targetModel = model else { return }
        let resolvedPath = (path?.isEmpty == false ? path! : "~")
        let cfg: [String: KoreProtocol.KoreJSONValue] = ["path": .string(resolvedPath)]
        Task {
            let ok: Bool
            if asNewTab || targetModel.selectedWindow == nil || !supportsSidebar {
                ok = await targetModel.createTab(flavor: .file, panelConfig: cfg)
            } else {
                ok = await targetModel.splitBlock(nil, direction: .horizontal, side: .after, flavor: .file, panelConfig: cfg)
            }
            if ok, let bid = targetModel.selectedBlock {
                activeBlockID = bid
                if !supportsSidebar {
                    mobileHomeTab = .projects
                    if navigationPath.last != bid {
                        navigationPath = [bid]
                    }
                }
            }
        }
    }

    /// Opens a first-class polymorphic Browser panel inside the active Tab (split right on iPad,
    /// new tab/panel pushed onto the active stack on iPhone).
    func openBrowser(url: String? = nil, in model: WorkspaceModel? = nil, asNewTab: Bool = false) {
        mainView = .workspace
        showMobileDrawer = false
        guard let targetModel = model else { return }
        let cfg: [String: KoreProtocol.KoreJSONValue]? = (url?.isEmpty == false) ? ["url": .string(url!)] : nil
        Task {
            let ok: Bool
            if asNewTab || targetModel.selectedWindow == nil || !supportsSidebar {
                ok = await targetModel.createTab(flavor: .browser, panelConfig: cfg)
            } else {
                ok = await targetModel.splitBlock(nil, direction: .horizontal, side: .after, flavor: .browser, panelConfig: cfg)
            }
            if ok, let bid = targetModel.selectedBlock {
                activeBlockID = bid
                if !supportsSidebar {
                    mobileHomeTab = .projects
                    if navigationPath.last != bid {
                        navigationPath = [bid]
                    }
                }
            }
        }
    }

    func openHostsCenter(tab: HostCommandCenterTab = .hosts) {
        hostsCenterInitialTab = tab
        showHostsCenterSheet = true
    }

    func openShare(sessionID: String? = nil, blockID: String? = nil, title: String? = nil) {
        shareSheetTarget = IOSShareSheetTarget(sessionID: sessionID, blockID: blockID, title: title)
    }

    func attach(window: UIWindow?) {
        self.window = window
        self.windowScene = window?.windowScene
        if let size = window?.bounds.size, size.width > 0, size.height > 0, lastLayoutWasPortrait == nil {
            applyLayoutSize(size)
        }
    }

    /// Updates default sidebar visibility for portrait vs landscape (hidden by default in
    /// portrait or narrow windows, shown by default in landscape unless the user hid it).
    func applyLayoutSize(_ size: CGSize) {
        guard size.width > 0, size.height > 0 else { return }
        let isPortrait = size.height > size.width
        let prefersSidebarOpen = !isPortrait && size.width >= 900
        if lastLayoutWasPortrait == nil {
            lastLayoutWasPortrait = isPortrait
            sidebarVisible = prefersSidebarOpen
        } else if lastLayoutWasPortrait != isPortrait {
            lastLayoutWasPortrait = isPortrait
            if isPortrait {
                sidebarVisible = false
            } else if prefersSidebarOpen && !userHidSidebarInLandscape {
                sidebarVisible = true
            }
        }
    }

    func toggleSidebar() {
        guard supportsSidebar else { return }
        withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
            sidebarVisible.toggle()
            if lastLayoutWasPortrait == false {
                userHidSidebarInLandscape = !sidebarVisible
            }
        }
    }

    func adjustPinchFontSize(by deltaPoints: Double) {
        let base = IOSPreferences.shared.baseFontSize
        let target = min(max(base + fontSizeOffset + deltaPoints, 8), 32)
        fontSizeOffset = target - base
    }

    func openSettings() {
        showSettingsSheet = true
    }

    func openConnect() {
        showConnectSheet = true
    }

    /// Selects a block for THIS window only, marks it viewed, updates the stream priority
    /// without overwriting other windows' selections, and optionally transfers terminal focus.
    func select(block id: String, in model: WorkspaceModel, focusTerminal: Bool = true) {
        activeBlockID = id
        if let sid = model.block(id)?.sessionID {
            selectedSessionID = sid
        }
        if let block = model.block(id) {
            IOSUnreadTracker.shared.markViewed(block: block)
        }
        // Keep the daemon stream's priority tier aligned with the most recently interacted pane
        // without changing other scenes' `activeBlockID`.
        if model.selectedBlock != id {
            model.select(block: id)
        }
        if focusTerminal {
            IOSTerminalFocusCoordinator.shared.requestFocusOnActivePane(in: window)
        }
    }

    /// Reconciles this window's selection when the placed panes change (initial connect or
    /// daemon-side block close), without mirroring another window's selection changes.
    func reconcileSelection(in model: WorkspaceModel) {
        let ids = model.allPaneIDs
        if let current = activeBlockID, ids.contains(current) {
            if let sid = model.block(current)?.sessionID, selectedSessionID == nil {
                selectedSessionID = sid
            }
            return
        }
        if let sid = selectedSessionID, let sameSession = model.tabs(in: sid).first.flatMap(model.representativeBlock(of:)),
           ids.contains(sameSession) {
            activeBlockID = sameSession
        } else if let modelSelected = model.selectedBlock, ids.contains(modelSelected) {
            activeBlockID = modelSelected
            selectedSessionID = model.block(modelSelected)?.sessionID
        } else if let first = ids.first {
            activeBlockID = first
            selectedSessionID = model.block(first)?.sessionID
        } else {
            activeBlockID = nil
            selectedSessionID = nil
        }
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

    func openFind(for blockID: String, in model: WorkspaceModel) {
        findBarBlockID = blockID
        refreshFindMatches(in: model, jumpToLatest: true)
    }

    func closeFind() {
        findBarBlockID = nil
        findMatches = []
        findCurrentIndex = nil
    }

    func refreshFindMatches(in model: WorkspaceModel, jumpToLatest: Bool = false) {
        guard let blockID = findBarBlockID, !findQuery.isEmpty else {
            findMatches = []
            findCurrentIndex = nil
            return
        }
        let matches = model.searchTerminal(blockID: blockID, query: findQuery, caseSensitive: findCaseSensitive)
        findMatches = matches
        guard !matches.isEmpty else {
            findCurrentIndex = nil
            return
        }
        if jumpToLatest || findCurrentIndex == nil {
            findCurrentIndex = matches.count - 1
        } else if let idx = findCurrentIndex {
            findCurrentIndex = min(max(0, idx), matches.count - 1)
        }
        if let idx = findCurrentIndex {
            model.scrollTerminalToDocumentRow(blockID: blockID, row: matches[idx].documentRow)
        }
    }

    func findNext(in model: WorkspaceModel) {
        guard let blockID = findBarBlockID else { return }
        if findMatches.isEmpty, !findQuery.isEmpty { refreshFindMatches(in: model) }
        guard !findMatches.isEmpty else { return }
        let next = ((findCurrentIndex ?? -1) + 1) % findMatches.count
        findCurrentIndex = next
        model.scrollTerminalToDocumentRow(blockID: blockID, row: findMatches[next].documentRow)
    }

    func findPrevious(in model: WorkspaceModel) {
        guard let blockID = findBarBlockID else { return }
        if findMatches.isEmpty, !findQuery.isEmpty { refreshFindMatches(in: model, jumpToLatest: true) }
        guard !findMatches.isEmpty else { return }
        let prev = ((findCurrentIndex ?? 0) - 1 + findMatches.count) % findMatches.count
        findCurrentIndex = prev
        model.scrollTerminalToDocumentRow(blockID: blockID, row: findMatches[prev].documentRow)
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
/// builds `UIKeyCommand` descriptors for iPadOS Cmd-hold discoverability, formats glyphs
/// for the iPadOS menu bar, and translates `pane.send_key` spellings into `KoreKeyEvent` values.
enum KoreIOSKeyChord {
    static func modifiers(_ flags: UIKeyModifierFlags) -> KoreModifiers {
        var mods: KoreModifiers = []
        if flags.contains(.control) { mods.insert(.ctrl) }
        if flags.contains(.alternate) { mods.insert(.alt) }
        if flags.contains(.shift) { mods.insert(.shift) }
        if flags.contains(.command) { mods.insert(.cmd) }
        return mods
    }

    static func uiModifierFlags(_ mods: KoreModifiers) -> UIKeyModifierFlags {
        var flags: UIKeyModifierFlags = []
        if mods.contains(.ctrl) { flags.insert(.control) }
        if mods.contains(.alt) { flags.insert(.alternate) }
        if mods.contains(.shift) { flags.insert(.shift) }
        if mods.contains(.cmd) { flags.insert(.command) }
        return flags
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

    static func uiKeyCommandInput(_ chord: KoreKeyChord) -> (input: String, modifiers: UIKeyModifierFlags)? {
        let input: String
        switch chord.key {
        case .character(let c):
            input = String(c)
        case .physical(let p):
            guard let c = usCharacters[p] else { return nil }
            input = String(c)
        case .function(let n):
            switch n {
            case 1: input = UIKeyCommand.f1
            case 2: input = UIKeyCommand.f2
            case 3: input = UIKeyCommand.f3
            case 4: input = UIKeyCommand.f4
            case 5: input = UIKeyCommand.f5
            case 6: input = UIKeyCommand.f6
            case 7: input = UIKeyCommand.f7
            case 8: input = UIKeyCommand.f8
            case 9: input = UIKeyCommand.f9
            case 10: input = UIKeyCommand.f10
            case 11: input = UIKeyCommand.f11
            case 12: input = UIKeyCommand.f12
            default: return nil
            }
        case .named(let n):
            switch n {
            case .enter: input = "\r"
            case .esc: input = UIKeyCommand.inputEscape
            case .tab: input = "\t"
            case .space: input = " "
            case .backspace: input = "\u{8}"
            case .delete: input = UIKeyCommand.inputDelete
            case .home: input = UIKeyCommand.inputHome
            case .end: input = UIKeyCommand.inputEnd
            case .pageup: input = UIKeyCommand.inputPageUp
            case .pagedown: input = UIKeyCommand.inputPageDown
            case .up: input = UIKeyCommand.inputUpArrow
            case .down: input = UIKeyCommand.inputDownArrow
            case .left: input = UIKeyCommand.inputLeftArrow
            case .right: input = UIKeyCommand.inputRightArrow
            case .insert: return nil
            }
        }
        return (input, uiModifierFlags(chord.modifiers))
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
/// shortcuts, the iPadOS Cmd-hold shortcut overlay, and the menu bar, with per-scene dispatch.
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

    private enum ExecutionSource {
        case router
        case command
    }

    enum HardwareKeyResult: Equatable {
        case forwarded
        case consumed(shouldRepeat: Bool)
        case suppressedByCommand
    }

    private struct KeyCommandsCacheKey: Equatable {
        let keymapVersion: UInt64
        let selector: Selector
        let activeMode: String?
        let connected: Bool
        let hasPane: Bool
        let hasUndoClose: Bool
        let supportsSidebar: Bool
        let hasShell: Bool
    }

    private final class CachedKeyCommandsEntry {
        weak var scene: UIWindowScene?
        let hadScene: Bool
        let key: KeyCommandsCacheKey
        let commands: [UIKeyCommand]

        init(scene: UIWindowScene?, key: KeyCommandsCacheKey, commands: [UIKeyCommand]) {
            self.scene = scene
            self.hadScene = scene != nil
            self.key = key
            self.commands = commands
        }
    }

    private var shells: [WeakShell] = []
    private var router: KoreKeyRouter
    private var keymapVersion: UInt64 = 0
    private var keyCommandsCache: [CachedKeyCommandsEntry] = []
    private var pendingTimer: Timer?
    private var routingScene: UIWindowScene?
    private var lastExecution: (canonical: KoreActionInvocation, source: ExecutionSource, uptime: TimeInterval)?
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

    func replaceKeymap(_ newKeymap: KoreKeymap) {
        keymap = newKeymap
        router.replaceKeymap(newKeymap)
        keymapVersion &+= 1
        keyCommandsCache.removeAll()
        syncRouterState()
    }

    /// Maps an action name to `UIMenuElement.RepeatBehavior` using the exact same
    /// catalog lookup as `KoreKeyRouter` so non-repeating actions (split, close,
    /// new tab, new session, zoom, etc.) never repeat when held via `UIKeyCommand`.
    static func repeatBehavior(for action: String, in router: KoreKeyRouter) -> UIMenuElement.RepeatBehavior {
        router.repeats(action) ? .repeatable : .nonRepeatable
    }

    func install(model: WorkspaceModel) {
        self.model = model
    }

    func register(_ shell: IOSSceneShellState) {
        shells.removeAll { $0.shell == nil || $0.shell === shell }
        shells.append(WeakShell(shell: shell))
    }

    var anyConnectSheetPresented: Bool {
        shells.compactMap(\.shell).contains { $0.showConnectSheet }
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

    /// Builds and caches `UIKeyCommand` descriptors directly from the active `KoreKeymap` for
    /// the iPadOS Cmd-hold shortcut discoverability overlay, with `wantsPriorityOverSystemBehavior`,
    /// catalog-driven `repeatBehavior`, and human-readable labels taken from the keymap / catalog.
    /// Rebuilt only when the keymap, active mode, or command availability inputs change.
    func adjustPinchFontSize(by deltaPoints: Double, in scene: UIWindowScene? = nil) {
        shell(for: scene)?.adjustPinchFontSize(by: deltaPoints)
    }

    func discoverableKeyCommands(action selector: Selector, in scene: UIWindowScene?) -> [UIKeyCommand] {
        let targetShell = shell(for: scene)
        let connected = model?.connected == true
        let hasPane = connected && selectedBlock(for: targetShell) != nil
        let hasUndoClose = connected
        let supportsSidebar = targetShell?.supportsSidebar == true
        let hasShell = targetShell != nil

        let cacheKey = KeyCommandsCacheKey(
            keymapVersion: keymapVersion,
            selector: selector,
            activeMode: activeMode,
            connected: connected,
            hasPane: hasPane,
            hasUndoClose: hasUndoClose,
            supportsSidebar: supportsSidebar,
            hasShell: hasShell
        )

        if let hit = keyCommandsCache.first(where: {
            ($0.hadScene ? $0.scene === scene : scene == nil) && $0.key == cacheKey
        }) {
            return hit.commands
        }

        struct ChordKey: Hashable {
            let input: String
            let modifiersRaw: Int
        }

        let previousScene = routingScene
        routingScene = scene
        defer { routingScene = previousScene }

        var seenChords = Set<ChordKey>()
        var commands: [UIKeyCommand] = []
        let encoder = JSONEncoder()

        for binding in keymap.bindings(mode: activeMode, startingWith: []) {
            guard !binding.keys.isSequence,
                  let chord = binding.keys.keys.first?.chord,
                  chord.modifiers.contains(.cmd) else {
                continue
            }
            // `client.settings` (Cmd+,) already carries a SwiftUI `.keyboardShortcut` in `IOSWorkspaceCommands`.
            if catalog.canonical(binding.invocation).action == "client.settings" {
                continue
            }
            guard canPerform(binding.invocation, in: scene),
                  let mapped = KoreIOSKeyChord.uiKeyCommandInput(chord) else {
                continue
            }
            let key = ChordKey(input: mapped.input, modifiersRaw: mapped.modifiers.rawValue)
            guard seenChords.insert(key).inserted else { continue }

            let label = discoverabilityTitle(for: binding)
            var plist: [String: String] = ["action": binding.action]
            if let args = binding.args, let data = try? encoder.encode(args),
               let json = String(data: data, encoding: .utf8) {
                plist["args"] = json
            }
            let cmd = UIKeyCommand(
                title: label,
                image: nil,
                action: selector,
                input: mapped.input,
                modifierFlags: mapped.modifiers,
                propertyList: plist
            )
            cmd.discoverabilityTitle = label
            cmd.wantsPriorityOverSystemBehavior = true
            cmd.repeatBehavior = Self.repeatBehavior(for: binding.action, in: router)
            commands.append(cmd)
        }

        keyCommandsCache.removeAll { entry in
            (entry.hadScene && entry.scene == nil)
                || (entry.hadScene ? entry.scene === scene : scene == nil)
        }
        keyCommandsCache.append(CachedKeyCommandsEntry(scene: scene, key: cacheKey, commands: commands))
        return commands
    }

    func performKeyCommand(_ command: UIKeyCommand, in scene: UIWindowScene?) {
        guard let plist = command.propertyList as? [String: String],
              let action = plist["action"] else {
            return
        }
        let args: IOSActionArgs?
        if let json = plist["args"], let data = json.data(using: .utf8) {
            args = try? JSONDecoder().decode(IOSActionArgs.self, from: data)
        } else {
            args = nil
        }
        perform(action, args, in: scene)
    }

    private func discoverabilityTitle(for binding: KoreResolvedBinding) -> String {
        let canonical = catalog.canonical(binding.invocation)
        if canonical.action == "client.tab.goto",
           let index = canonical.args?["index"]?.numberValue.map(Int.init) {
            return index == -1 ? "Go to Last Tab" : "Go to Tab \(index)"
        }
        if canonical.action == "pane.send_key", let desc = binding.description, !desc.isEmpty {
            return sentenceCase(desc)
        }
        if let title = catalog[binding.action]?.title, !title.isEmpty {
            return title
        }
        if let title = catalog[canonical.action]?.title, !title.isEmpty {
            return title
        }
        if let desc = binding.description, !desc.isEmpty {
            return sentenceCase(desc)
        }
        return binding.action
    }

    private func sentenceCase(_ text: String) -> String {
        guard let first = text.first else { return text }
        return String(first).uppercased() + text.dropFirst()
    }

    /// Routes every hardware keyboard press through `KoreKeyRouter` (not only Cmd chords).
    func handleHardwareKey(_ key: UIKey, in scene: UIWindowScene? = nil, isRepeat: Bool = false) -> HardwareKeyResult {
        guard let press = KoreIOSKeyChord.press(for: key, isRepeat: isRepeat) else { return .forwarded }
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
            return .forwarded
        case .swallowed:
            return .consumed(shouldRepeat: false)
        case .pending:
            schedulePendingTimeout()
            return .consumed(shouldRepeat: false)
        case .perform(let perform):
            let canonical = catalog.canonical(perform.invocation)
            // Guard against cross-source double-execution when UIKit fires a UIKeyCommand
            // immediately before `pressesBegan` for the same chord. Keep `lastExecution`
            // intact so the UIKeyCommand path remains the single owner of that held chord.
            if !isRepeat,
               let last = lastExecution,
               last.source == .command,
               last.canonical == canonical,
               now - last.uptime < 0.15 {
                return .suppressedByCommand
            }
            lastExecution = (canonical, .router, now)
            execute(perform.invocation, in: scene)
            return .consumed(shouldRepeat: router.repeats(perform.binding.action))
        }
    }

    func perform(_ action: String, _ args: IOSActionArgs? = nil, in scene: UIWindowScene? = nil) {
        let invocation = KoreActionInvocation(action: action, args: args)
        let canonical = catalog.canonical(invocation)
        let now = ProcessInfo.processInfo.systemUptime
        // Guard against UIKit firing a menu / UIKeyCommand shortcut immediately after
        // `pressesBegan` already routed and executed the same chord.
        if let last = lastExecution,
           last.source == .router,
           last.canonical == canonical,
           now - last.uptime < 0.15 {
            return
        }
        lastExecution = (canonical, .command, now)
        router.perform(invocation)
        syncRouterState()
        execute(invocation, in: scene)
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

    func canPerform(_ invocation: KoreActionInvocation, in scene: UIWindowScene? = nil) -> Bool {
        let action = catalog.canonical(invocation).action
        let connected = model?.connected == true
        let targetShell = shell(for: scene)
        let hasPane = connected && selectedBlock(for: targetShell) != nil
        switch action {
        case "pane.split", "pane.close", "pane.zoom", "pane.focus", "pane.focus_next", "pane.focus_previous",
             "pane.move", "pane.send_key", "pane.select_all", "pane.copy", "pane.paste", "pane.reset",
             "client.scroll.top", "client.scroll.bottom", "client.scroll.page_up", "client.scroll.page_down",
             "client.scroll.lines", "client.tab.close", "client.tab.unread":
            return hasPane
        case "pane.float":
            let isFloating = selectedBlock(for: targetShell).flatMap { model?.block($0)?.layerKind } == .floating
            return hasPane && (isFloating || (model?.selectedWindowPaneCount ?? 0) >= 2)
        case "pane.new_floating":
            return connected && model?.selectedSession != nil
        case "pane.minimize_floating", "pane.minimize_all_floating", "pane.lower_floating":
            return connected && (model?.selectedWindow?.layers.contains(where: { $0.kind == .floating }) == true)
        case "client.tab.new", "session.new", "session.refresh", "client.tab.next", "client.tab.previous",
             "client.tab.goto", "client.host.disconnect", "session.undo_close", "client.undo_close",
             "focus_history.reverse", "client.navigation.back":
            return connected
        case "client.navigation.forward":
            return connected && model?.canNavigateForward == true
        case "client.sidebar.toggle":
            return targetShell?.supportsSidebar == true
        case "client.palette.toggle", "client.palette.open", "client.switcher.toggle", "session.switch":
            return targetShell != nil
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
        case "client.palette.toggle", "client.palette.open":
            withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                targetShell?.showSessionSwitcher = false
                targetShell?.showCommandPalette.toggle()
            }
            return
        case "client.switcher.toggle", "session.switch":
            withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                targetShell?.showCommandPalette = false
                targetShell?.showSessionSwitcher.toggle()
            }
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

        guard canPerform(invocation, in: scene), let model else { return }
        let selected = selectedBlock(for: targetShell)

        switch resolved.action {
        case "pane.split":
            guard let id = selected else { return }
            let rawDir = args?["direction"]?.stringValue ?? "auto"
            let direction = rawDir == "auto" ? longerSide(of: id) : rawDir
            Task {
                await model.split(block: id, direction: direction)
                if let created = model.selectedBlock {
                    selectBlockInScene(created, in: model, shell: targetShell)
                }
            }
        case "pane.close":
            if let id = selected { Task { await model.closeBlock(id) } }
        case "client.tab.close":
            if let tab = model.tab(containing: selected) { Task { await model.closeTab(tab) } }
        case "pane.zoom":
            if let id = selected { Task { await model.zoom(block: id) } }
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
            Task {
                if await model.undoClose(), let restored = model.selectedBlock {
                    selectBlockInScene(restored, in: model, shell: targetShell)
                }
            }
        case "focus_history.reverse", "client.navigation.back":
            Task {
                await model.navigateFocusBack()
                if let focused = model.selectedBlock {
                    selectBlockInScene(focused, in: model, shell: targetShell)
                }
            }
        case "client.navigation.forward":
            model.navigateFocusForward()
            if let focused = model.selectedBlock {
                selectBlockInScene(focused, in: model, shell: targetShell)
            }
        case "pane.focus":
            guard let dir = args?["direction"]?.stringValue.flatMap(KoreFocusDirection.init(rawValue:)),
                  let window = focusWindow(for: targetShell),
                  let target = KoreFocusNavigation.neighbor(dir, in: window, wrap: args?["wrap"]?.boolValue ?? true)
            else { return }
            selectBlockInScene(target, in: model, shell: targetShell)
        case "pane.focus_next", "pane.focus_previous":
            guard let window = focusWindow(for: targetShell) else { return }
            let next = resolved.action == "pane.focus_next"
                ? KoreFocusNavigation.nextPane(in: window, wrap: true)
                : KoreFocusNavigation.previousPane(in: window, wrap: true)
            if let next { selectBlockInScene(next, in: model, shell: targetShell) }
        case "pane.move":
            guard let id = selected, let raw = args?["direction"]?.stringValue,
                  let direction = KoreFocusDirection(rawValue: raw), let window = focusWindow(for: targetShell),
                  let target = KoreFocusNavigation.neighbor(direction, in: window, wrap: false) else { return }
            Task { await model.moveBlock(id, beside: target, direction: raw) }
        case "pane.send_key":
            if let id = selected, let key = args?["key"]?.stringValue,
               let event = KoreIOSKeyChord.keyEvent(forSpelling: key) {
                if event.modifiers.contains(.option), !KoreOptionAsAlt.effective().treatsOptionAsAlt(event.modifiers) {
                    let modeBits = model.livePanes.paneState(for: id)?.viewport.modeBits ?? 0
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
            let newSession = resolved.action == "session.new"
            Task {
                defer { creatingBlock = false }
                if newSession { await model.newSession() } else { await model.newTab(besideBlock: selected) }
                if let created = model.selectedBlock {
                    selectBlockInScene(created, in: model, shell: targetShell)
                }
            }
        case "client.tab.next", "client.tab.previous":
            let order = model.tabOrder
            guard !order.isEmpty else { return }
            let index = model.tab(containing: selected).flatMap(order.firstIndex(of:)) ?? 0
            let step = resolved.action == "client.tab.next" ? 1 : order.count - 1
            selectTabInScene(order[(index + step) % order.count], in: model, shell: targetShell)
        case "client.tab.goto":
            let order = model.tabOrder
            guard let index = args?["index"]?.numberValue.map({ Int($0) }), !order.isEmpty else { return }
            if index == -1 {
                selectTabInScene(order[order.count - 1], in: model, shell: targetShell)
            } else if (1...order.count).contains(index) {
                selectTabInScene(order[index - 1], in: model, shell: targetShell)
            }
        case "client.tab.unread":
            if let id = selected, let block = model.block(id) {
                IOSUnreadTracker.shared.toggleUnread(block: block)
            }
        case "session.refresh":
            Task { await model.refresh() }
        case "client.host.disconnect":
            IOSAppLifecycleCoordinator.shared.markUserDisconnected()
            IOSHostStore.shared.didDisconnect()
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

    private func selectedBlock(for shell: IOSSceneShellState?) -> String? {
        if let active = shell?.activeBlockID, model?.block(active) != nil {
            return active
        }
        return model?.selectedBlock ?? model?.allPaneIDs.first
    }

    private func selectTabInScene(_ tab: KoreTabRef, in model: WorkspaceModel, shell: IOSSceneShellState?) {
        model.select(tab: tab)
        if let pane = model.representativeBlock(of: tab) {
            selectBlockInScene(pane, in: model, shell: shell)
        }
    }

    private func selectBlockInScene(_ blockID: String, in model: WorkspaceModel, shell: IOSSceneShellState?) {
        if let shell {
            shell.select(block: blockID, in: model, focusTerminal: true)
        } else {
            model.select(block: blockID)
            if let block = model.block(blockID) {
                IOSUnreadTracker.shared.markViewed(block: block)
            }
            IOSTerminalFocusCoordinator.shared.requestFocusOnActivePane(in: nil)
        }
    }

    private func focusWindow(for shell: IOSSceneShellState?) -> KoreWindowView? {
        guard var window = model?.windowView(containing: selectedBlock(for: shell)) else { return nil }
        if let selected = selectedBlock(for: shell) { window.focusedBlockID = selected }
        return window
    }

    private func longerSide(of id: String) -> String {
        guard let viewport = model?.livePanes.paneState(for: id)?.viewport, viewport.rows > 0 else { return "right" }
        return viewport.cols >= viewport.rows * 2 ? "right" : "down"
    }

    private func pageRows(_ id: String) -> Int {
        max(1, (model?.livePanes.paneState(for: id)?.viewport.rows ?? 24) - 1)
    }
}

/// Native iPadOS 26 menu bar commands driven by `KoreWorkbench` (spec §2.4 / S8).
///
/// Router-owned chords are exposed to the iPadOS Cmd-hold overlay via `UIKeyCommand` on
/// `TerminalInputUIView` (with `wantsPriorityOverSystemBehavior` and keymap labels) while
/// menu items display chord glyphs and route through `actions.perform(...)`.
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
            Button("Command Palette…") {
                actions.perform("client.palette.toggle")
            }
            .keyboardShortcut("p", modifiers: [.command, .shift])
            Button("Quick Session Switcher…") {
                actions.perform("client.switcher.toggle")
            }
            .keyboardShortcut("k", modifiers: [.command])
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
            item("pane.float")
            item("pane.new_floating")
            item("pane.minimize_floating")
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
