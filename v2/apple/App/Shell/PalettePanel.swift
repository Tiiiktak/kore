#if os(macOS)
import AppKit
import Combine
import SwiftUI
import KoreDesign
import KoreWorkbench
import KoreProtocol

/// What the palette panel shows. Rex uses one panel (`CommandPalettePanel`)
/// for the command palette, Change Session, the Add Remote Host address
/// field and the rename fields.
enum PaletteMode: Equatable {
    case commands
    case sessions
    case address
    case rename(PaletteRenameTarget)
}

/// What a rename field renames: a pane (`session.set_block_label`), a tab
/// (`session.set_window_label`) or a session (`session.set_label`).
enum PaletteRenameTarget: Equatable {
    case pane(blockID: String)
    case tab(KoreTabRef)
    case session(String)
}

/// Rex 1.0.1's panel, measured from the AX tree and 2x captures
/// (`research/rex-ui-compare/rex-ax-05-*.txt`, `rex-ax-02-addremotehost.txt`,
/// `rex-ax-14-header-doubleclick-rename.txt`): 330 wide, centred on the
/// window with its top 76 pt below the window's top, a 40 pt search header,
/// 28 pt rows inside a list padded 5 pt top and bottom, a 34 pt footer, a
/// 38 pt pinned list, at most 500 pt tall.
enum PaletteMetrics {
    static let width: CGFloat = 330
    static let topOffset: CGFloat = 76
    static let headerHeight: CGFloat = 40
    static let rowHeight: CGFloat = 28
    static let listPadding: CGFloat = 5
    static let footerHeight: CGFloat = 34
    static let pinnedHeight: CGFloat = 38
    static let hintHeight: CGFloat = 48
    static let maxHeight: CGFloat = 500
    static let cornerRadius: CGFloat = 14
    /// The search text starts 35 pt from the panel's left edge (780 − 745).
    static let textLeading: CGFloat = 35
}

/// One row of the panel.
struct PaletteRow: Identifiable {
    let id: String
    let title: String
    var detail: String? = nil
    var checked = false
    let run: @MainActor () -> Void
}

/// The panel's contents for one presentation.
@MainActor
final class PaletteState: ObservableObject {
    @Published private(set) var mode: PaletteMode = .commands
    @Published var query = "" { didSet { if query != oldValue { rebuild(); message = nil } } }
    @Published var highlighted = 0
    @Published private(set) var rows: [PaletteRow] = []
    @Published private(set) var pinned: [PaletteRow] = []
    /// A hint or an error shown in place of the list (Add Remote Host).
    @Published var message: (text: String, isError: Bool)?
    /// Bumped on each presentation so the field takes focus again.
    @Published private(set) var focusToken = 0

    var placeholder: String {
        switch mode {
        case .commands: return "Search Commands"
        case .sessions: return "Change Session"
        case .address: return "ssh://me@host, https://host, kore://pair…"
        case .rename(let target):
            return PaletteContent.currentTitle(of: target)
        }
    }

    var showsFooter: Bool { mode == .commands }

    func reset(_ mode: PaletteMode) {
        self.mode = mode
        query = ""
        message = nil
        rebuild()
        highlighted = PaletteContent.initialHighlight(mode: mode, rows: rows)
        focusToken += 1
    }

    func rebuild() {
        rows = PaletteContent.rows(mode: mode, query: query)
        pinned = PaletteContent.pinned(mode: mode, query: query)
        if !(rows.indices.contains(highlighted)) { highlighted = 0 }
        if mode != .sessions { highlighted = 0 }
        PalettePanelController.shared.relayout()
    }

    /// The panel's height for the current contents.
    var height: CGFloat {
        var h = PaletteMetrics.headerHeight
        if mode == .address {
            h += PaletteMetrics.hintHeight
        } else {
            let count = max(rows.count, 1)
            let list = CGFloat(count) * PaletteMetrics.rowHeight + PaletteMetrics.listPadding * 2
            h += list
        }
        if !pinned.isEmpty { h += PaletteMetrics.pinnedHeight * CGFloat(pinned.count) }
        if showsFooter { h += PaletteMetrics.footerHeight }
        return min(h, PaletteMetrics.maxHeight)
    }

    func move(_ delta: Int) {
        let count = rows.count + pinned.count
        guard count > 0 else { return }
        highlighted = (highlighted + delta + count) % count
    }

    /// Return: runs the highlighted row; in the address and rename fields
    /// the typed text is the answer.
    func submit() {
        let text = query.trimmingCharacters(in: .whitespacesAndNewlines)
        switch mode {
        case .address:
            if let problem = PaletteContent.connect(address: text) {
                message = (problem, true)
            }
            return
        case .rename(let target) where !text.isEmpty:
            PalettePanelController.shared.dismiss()
            PaletteContent.rename(target, to: text)
            return
        default:
            break
        }
        let all = rows + pinned
        guard all.indices.contains(highlighted) else { NSSound.beep(); return }
        let row = all[highlighted]
        PalettePanelController.shared.dismiss()
        // After the panel is gone, so the action sees the workspace key.
        DispatchQueue.main.async { row.run() }
    }

    func run(_ row: PaletteRow) {
        PalettePanelController.shared.dismiss()
        DispatchQueue.main.async { row.run() }
    }
}

// MARK: - Contents

@MainActor
enum PaletteContent {
    /// Rex's palette opens on these rows, in this order
    /// (`rex-ax-05-palette.txt`); the rest follow in the catalog's order.
    /// Titles are the palette's own where they differ from the catalog's.
    static let leading: [(action: String, title: String?)] = [
        ("session.switch", nil), ("session.rename", nil), ("client.tab.rename", nil), ("client.host.add", nil),
        ("session.new", nil), ("client.tab.new", nil), ("pane.go_to_directory", nil), ("client.window.new", nil),
        ("client.tab.previous", nil), ("client.tab.next", nil),
        ("client.tab.move.backward", "Move Tab Up"), ("client.tab.move.forward", "Move Tab Down"),
        ("client.tab.move_to_new_window", nil), ("client.tab.move_to_previous_session", nil),
        ("client.tab.move_to_next_session", nil), ("client.tab.mute", nil), ("client.tab.unread", nil),
        ("client.tab.close", nil), ("client.tab.close_others", nil), ("session.previous", nil),
        ("session.next", nil), ("session.refresh", nil), ("session.collapse_others", nil),
    ]

    static func rows(mode: PaletteMode, query: String) -> [PaletteRow] {
        switch mode {
        case .commands: return commandRows(query: query)
        case .sessions: return sessionRows(query: query)
        case .address: return []
        case .rename(let target):
            return [PaletteRow(id: "restore", title: "Restore Default Title") { rename(target, to: "") }]
        }
    }

    static func pinned(mode: PaletteMode, query: String) -> [PaletteRow] {
        guard mode == .sessions, query.isEmpty else { return [] }
        let actions = WorkspaceActions.shared
        guard actions.canPerform(KoreActionInvocation(action: "session.new")) else { return [] }
        return [PaletteRow(id: "pinned.session.new", title: actions.title("session.new"),
                           detail: actions.shortcutLabel("session.new")) { actions.perform("session.new") }]
    }

    static func initialHighlight(mode: PaletteMode, rows: [PaletteRow]) -> Int {
        guard mode == .sessions else { return 0 }
        return rows.firstIndex(where: \.checked) ?? 0
    }

    // Commands

    private static func commandRows(query: String) -> [PaletteRow] {
        let actions = WorkspaceActions.shared
        var seen = Set<String>()
        var ordered: [(String, String)] = []
        for (action, title) in leading {
            guard let info = actions.catalog[action], let catalogTitle = info.title else { continue }
            seen.insert(action)
            ordered.append((action, title ?? catalogTitle))
        }
        for info in actions.catalog.actions where !seen.contains(info.name) {
            guard let title = info.title, !info.name.hasPrefix("client.setting."),
                  info.args?.required.isEmpty ?? true else { continue }
            ordered.append((info.name, title))
        }
        let extraCommands: [(action: String, title: String, keywords: String)] = [
            ("kore.overview.toggle", "总览面板 · Overview Dashboard", "overview dashboard telemetry hosts 总览"),
            ("kore.files.open", "远端文件浏览器 · Remote Files Explorer", "files explorer remote directory 远端 文件 浏览"),
            ("kore.browser.open", "嵌入式预览浏览器 · Preview Browser", "browser web preview localhost port 浏览器 预览"),
            ("kore.hosts.center", "主机与配对控制中心 · Host Command Center", "hosts pairing qr tunnel relay notifications 主机 配对 转发 通知"),
            ("kore.session.share", "分享当前会话 · Share Session Link", "share link readonly interactive token 分享 会话"),
        ]
        for extra in extraCommands where !seen.contains(extra.action) {
            seen.insert(extra.action)
            ordered.append((extra.action, extra.title))
        }
        let extraKeywordMap = Dictionary(uniqueKeysWithValues: extraCommands.map { ($0.action, $0.keywords) })
        let available = ordered.filter { actions.canPerform(KoreActionInvocation(action: $0.0)) }
        let q = query.trimmingCharacters(in: .whitespaces).lowercased()
        let matched: [(String, String)]
        if q.isEmpty {
            matched = available
        } else {
            matched = available.compactMap { action, title -> ((String, String), Int)? in
                let info = actions.catalog[action]
                let extra = "\(info?.category ?? "") \(info?.keywords ?? "") \(extraKeywordMap[action] ?? "") \(action)".lowercased()
                return score(q, title: title.lowercased(), extra: extra).map { ((action, title), $0) }
            }
            .enumerated()
            .sorted { $0.element.1 != $1.element.1 ? $0.element.1 > $1.element.1 : $0.offset < $1.offset }
            .map(\.element.0)
        }
        return matched.map { action, title in
            PaletteRow(id: action, title: title, detail: actions.shortcutLabel(action)) { actions.perform(action) }
        }
    }

    /// Ranking in the spirit of Rex's `CommandPaletteRanking`: a title
    /// prefix beats a word prefix, which beats a substring, then a
    /// subsequence; keywords count after the title.
    static func score(_ q: String, title: String, extra: String) -> Int? {
        if title.hasPrefix(q) { return 400 - title.count }
        if title.split(separator: " ").contains(where: { $0.hasPrefix(q) }) { return 300 - title.count }
        if title.contains(q) { return 250 - title.count }
        if isSubsequence(q, of: title) { return 200 - title.count }
        if extra.contains(q) { return 100 }
        return nil
    }

    private static func isSubsequence(_ q: String, of s: String) -> Bool {
        var it = s.makeIterator()
        return q.allSatisfy { c in
            while let next = it.next() { if next == c { return true } }
            return false
        }
    }

    // Sessions

    private static func sessionRows(query: String) -> [PaletteRow] {
        guard let model = WorkspaceActions.shared.model, model.connected else { return [] }
        let q = query.trimmingCharacters(in: .whitespaces).lowercased()
        return model.sessions.compactMap { session -> PaletteRow? in
            let label = model.sessionLabel(session)
            if !q.isEmpty, score(q, title: label.lowercased(), extra: session.lowercased()) == nil { return nil }
            return PaletteRow(id: session, title: label, checked: session == model.selectedSession) {
                WorkspaceActions.shared.switchSession(to: session)
            }
        }
    }

    // Rename

    /// The field's placeholder: what the target is called now.
    static func currentTitle(of target: PaletteRenameTarget) -> String {
        guard let model = WorkspaceActions.shared.model else { return "Title" }
        switch target {
        case .pane(let id): return model.block(id).map { PaneTitle.headerTitle($0, fallback: id) } ?? "Pane Title"
        case .tab(let tab): return model.window(tab).map { SidebarText.tabTitle($0, in: model) } ?? "Tab Title"
        case .session(let id): return model.sessionLabel(id)
        }
    }

    static func rename(_ target: PaletteRenameTarget, to title: String) {
        guard let model = WorkspaceActions.shared.model else { return }
        switch target {
        case .pane(let id): Task { await model.renameBlock(id, title: title) }
        case .tab(let tab): model.renameTab(tab, title: title)
        case .session(let id): model.renameSession(id, title: title)
        }
    }

    // Address

    /// Rex's Return in Add Remote Host: an address already saved connects
    /// to that host; a new one opens the host sheet with it typed in, for
    /// the token or pairing code a Kore daemon needs. A `kore://pair` link
    /// opens the sheet ready to pair. Returns a problem to show instead.
    static func connect(address raw: String) -> String? {
        if case .failure(let problem) = KoreHostAddress.classify(raw) { return problem.localizedDescription }
        guard let model = WorkspaceActions.shared.model else { return nil }
        let shell = WorkspaceActions.shared.shell
        PalettePanelController.shared.dismiss()
        if let saved = KoreHostDirectory.match(raw, in: model.hosts) {
            Task { await model.connect(toHost: saved.id) }
        } else {
            shell?.addHost(address: raw)
        }
        return nil
    }
}

// MARK: - Panel window

/// A borderless panel that can take the keyboard, like Rex's
/// `CommandPalettePanel`.
final class PaletteNSPanel: NSPanel {
    var onCancel: (() -> Void)?
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
    override func cancelOperation(_ sender: Any?) { onCancel?() }
}

/// Presents the palette panel over the frontmost workspace window.
@MainActor
final class PalettePanelController: NSObject, NSWindowDelegate {
    static let shared = PalettePanelController()

    let state = PaletteState()
    private var panel: PaletteNSPanel?
    private var hostingView: NSHostingView<AnyView>?
    private var appliedStyle: KoreAppearanceStyle?
    private var appliedReduceTransparency: Bool?
    private var appearanceCancellable: AnyCancellable?
    private var workspaceObserver: NSObjectProtocol?
    private weak var parent: NSWindow?
    private var dismissing = false

    override init() {
        super.init()
        appearanceCancellable = KoreSettingsWindowController.shared.store.objectWillChange
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.refreshAppearanceIfNeeded()
                }
            }
        workspaceObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.refreshAppearanceIfNeeded()
            }
        }
    }

    var isVisible: Bool { panel?.isVisible == true }
    var mode: PaletteMode? { isVisible ? state.mode : nil }

    /// Opens the panel in `mode`, or closes it when it already shows that
    /// mode (⇧⌘P toggles).
    func toggle(_ mode: PaletteMode, over window: NSWindow?) {
        if isVisible, state.mode == mode { dismiss(); return }
        present(mode, over: window)
    }

    func present(_ mode: PaletteMode, over window: NSWindow?) {
        guard let window = window ?? parent ?? NSApp.mainWindow else { return }
        let panel = self.panel ?? makePanel()
        if let old = parent, old !== window { old.removeChildWindow(panel) }
        parent = window
        panel.appearance = Self.appearance(for: window)
        refreshAppearanceIfNeeded()
        state.reset(mode)
        relayout()
        if panel.parent == nil { window.addChildWindow(panel, ordered: .above) }
        panel.makeKeyAndOrderFront(nil)
    }

    func dismiss() {
        guard let panel, panel.isVisible, !dismissing else { return }
        dismissing = true
        defer { dismissing = false }
        let parent = self.parent
        parent?.removeChildWindow(panel)
        panel.orderOut(nil)
        state.query = ""
        // Hand the keyboard back to the workspace (its terminal).
        if let parent, NSApp.keyWindow == nil || NSApp.keyWindow === panel { parent.makeKey() }
    }

    /// Sizes and places the panel: 330 wide, centred on the window, its
    /// top 76 pt below the window's top; it grows and shrinks downward.
    func relayout() {
        guard let panel, let parent else { return }
        let height = state.height
        let frame = parent.frame
        let origin = NSPoint(x: (frame.midX - PaletteMetrics.width / 2).rounded(.down),
                             y: frame.maxY - PaletteMetrics.topOffset - height)
        panel.setFrame(NSRect(origin: origin, size: NSSize(width: PaletteMetrics.width, height: height)),
                       display: true)
    }

    private func makePanel() -> PaletteNSPanel {
        let panel = PaletteNSPanel(contentRect: NSRect(x: 0, y: 0, width: PaletteMetrics.width, height: 200),
                                   styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: true)
        panel.isFloatingPanel = false
        panel.hidesOnDeactivate = true
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.isReleasedWhenClosed = false
        panel.animationBehavior = .utilityWindow
        panel.title = "Command Palette"
        panel.setAccessibilitySubrole(.systemDialog)
        panel.delegate = self
        panel.onCancel = { [weak self] in self?.dismiss() }

        let style = Self.style
        let reduce = NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency
        let root = PalettePanelView(state: state)
            .environment(\.koreAppearanceStyle, style)
        let hosting = NSHostingView(rootView: AnyView(root))
        hosting.sizingOptions = []
        self.hostingView = hosting
        self.appliedStyle = style
        self.appliedReduceTransparency = reduce
        panel.contentView = Self.background(hosting: hosting, style: style, reduceTransparency: reduce)
        self.panel = panel
        return panel
    }

    /// Reactively updates the SwiftUI `.koreAppearanceStyle` and rebuilds the
    /// `NSGlassEffectView` vs `NSVisualEffectView` container whenever
    /// `interface.appearance.style` or Reduce Transparency changes.
    func refreshAppearanceIfNeeded() {
        guard let panel, let hosting = hostingView else { return }
        if let parent {
            panel.appearance = Self.appearance(for: parent)
        }
        let style = Self.style
        let reduce = NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency
        guard style != appliedStyle || reduce != appliedReduceTransparency else { return }
        appliedStyle = style
        appliedReduceTransparency = reduce
        hosting.rootView = AnyView(
            PalettePanelView(state: state)
                .environment(\.koreAppearanceStyle, style)
        )
        hosting.removeFromSuperview()
        hosting.translatesAutoresizingMaskIntoConstraints = true
        panel.contentView = Self.background(hosting: hosting, style: style, reduceTransparency: reduce)
    }

    /// The Color Scheme setting (Auto follows the workspace window).
    private static func appearance(for window: NSWindow) -> NSAppearance? {
        switch KoreSettingsWindowController.shared.store.choice(forKey: "interface.appearance.scheme") {
        case "light": return NSAppearance(named: .aqua)
        case "dark": return NSAppearance(named: .darkAqua)
        default: return window.effectiveAppearance
        }
    }

    private static var style: KoreAppearanceStyle {
        KoreSettingsWindowController.shared.store.choice(forKey: "interface.appearance.style") == "classic" ? .classic : .glass
    }

    /// Liquid Glass on macOS 26 (Glass style, transparency allowed); a
    /// popover material otherwise.
    private static func background(hosting: NSView, style: KoreAppearanceStyle, reduceTransparency: Bool) -> NSView {
        if #available(macOS 26.0, *), style == .glass, !reduceTransparency {
            let glass = NSGlassEffectView()
            glass.style = .regular
            glass.cornerRadius = PaletteMetrics.cornerRadius
            glass.contentView = hosting
            return glass
        }
        let visual = NSVisualEffectView()
        visual.material = .popover
        visual.blendingMode = .behindWindow
        visual.state = .active
        visual.wantsLayer = true
        visual.layer?.cornerRadius = PaletteMetrics.cornerRadius
        visual.layer?.masksToBounds = true
        hosting.translatesAutoresizingMaskIntoConstraints = false
        visual.addSubview(hosting)
        NSLayoutConstraint.activate([
            hosting.leadingAnchor.constraint(equalTo: visual.leadingAnchor),
            hosting.trailingAnchor.constraint(equalTo: visual.trailingAnchor),
            hosting.topAnchor.constraint(equalTo: visual.topAnchor),
            hosting.bottomAnchor.constraint(equalTo: visual.bottomAnchor),
        ])
        return visual
    }

    // Rex closes the panel when it loses the keyboard (a click elsewhere).
    func windowDidResignKey(_ notification: Notification) {
        DispatchQueue.main.async { [weak self] in
            guard let self, let panel = self.panel, panel.isVisible, !panel.isKeyWindow else { return }
            self.dismiss()
        }
    }
}

// MARK: - Panel view

struct PalettePanelView: View {
    @ObservedObject var state: PaletteState
    @FocusState private var searchFocused: Bool
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().opacity(0.6)
            if state.mode == .address {
                hint
            } else {
                list
            }
            if !state.pinned.isEmpty {
                Divider().opacity(0.6).padding(.horizontal, 5)
                ForEach(Array(state.pinned.enumerated()), id: \.element.id) { offset, row in
                    rowView(row, index: state.rows.count + offset)
                        .padding(.horizontal, PaletteMetrics.listPadding)
                        .frame(height: PaletteMetrics.pinnedHeight - 1)
                }
                .accessibilityElement(children: .contain)
                .accessibilityLabel("Pinned Commands")
            }
            if state.showsFooter { footer }
        }
        .frame(width: PaletteMetrics.width)
        .frame(maxHeight: .infinity, alignment: .top)
        // Rex's panel reads as nearly opaque (249–255 in Light over a
        // dark pane); the glass keeps its edge and a trace of what's behind.
        .background(scheme == .dark ? Color.black.opacity(0.28) : Color.white.opacity(0.78))
        .onAppear { searchFocused = true }
        .onChange(of: state.focusToken) { _, _ in
            DispatchQueue.main.async { searchFocused = true }
        }
    }

    private var header: some View {
        ZStack(alignment: .leading) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(.secondary)
                .padding(.leading, 13)
            TextField("Command Palette Search", text: $state.query, prompt: Text(state.placeholder))
                .textFieldStyle(.plain)
                .font(.system(size: 14))
                .focused($searchFocused)
                .padding(.leading, PaletteMetrics.textLeading)
                .padding(.trailing, 14)
                .onSubmit { state.submit() }
                .onKeyPress(.downArrow) { state.move(1); return .handled }
                .onKeyPress(.upArrow) { state.move(-1); return .handled }
                .onKeyPress(.escape) { PalettePanelController.shared.dismiss(); return .handled }
                .onKeyPress(keys: [.return]) { press in
                    guard press.modifiers.contains(.command), state.mode == .commands else { return .ignored }
                    let all = state.rows + state.pinned
                    guard all.indices.contains(state.highlighted) else { return .handled }
                    let actionID = all[state.highlighted].id
                    PalettePanelController.shared.dismiss()
                    DispatchQueue.main.async {
                        KoreSettingsWindowController.shared.showShortcutEditor(forAction: actionID)
                    }
                    return .handled
                }
        }
        .frame(height: PaletteMetrics.headerHeight)
    }

    private var hint: some View {
        let message = state.message
        return Text(message?.text ?? "Type the address, ssh:// login, or kore://pair link")
            .font(.system(size: 13))
            .foregroundStyle(message?.isError == true ? AnyShapeStyle(Color.red) : AnyShapeStyle(.secondary))
            .lineLimit(2)
            .padding(.horizontal, 15)
            .frame(maxWidth: .infinity, minHeight: PaletteMetrics.hintHeight - 1, alignment: .leading)
            .accessibilityLabel("Commands")
    }

    private var list: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(Array(state.rows.enumerated()), id: \.element.id) { index, row in
                        rowView(row, index: index).id(row.id)
                    }
                    if state.rows.isEmpty {
                        Text(state.mode == .sessions ? "No Matching Sessions" : "No Matching Commands")
                            .font(.system(size: 13))
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, minHeight: PaletteMetrics.rowHeight, alignment: .leading)
                            .padding(.leading, 15)
                    }
                }
                .padding(.vertical, PaletteMetrics.listPadding)
                .padding(.horizontal, PaletteMetrics.listPadding)
            }
            .scrollIndicators(.automatic)
            .accessibilityLabel("Commands")
            .onChange(of: state.highlighted) { _, index in
                if state.rows.indices.contains(index) { proxy.scrollTo(state.rows[index].id) }
            }
            .onChange(of: state.focusToken) { _, _ in
                if let first = state.rows.first { proxy.scrollTo(first.id, anchor: .top) }
                if state.rows.indices.contains(state.highlighted) { proxy.scrollTo(state.rows[state.highlighted].id) }
            }
        }
    }

    private func rowView(_ row: PaletteRow, index: Int) -> some View {
        let isHighlighted = index == state.highlighted
        return HStack(spacing: 8) {
            Text(row.title)
                .font(.system(size: 13))
                .lineLimit(1)
            Spacer(minLength: 8)
            if let detail = row.detail {
                Text(detail)
                    .font(.system(size: 12))
                    .foregroundStyle(isHighlighted ? AnyShapeStyle(Color.white.opacity(0.85)) : AnyShapeStyle(.secondary))
            }
            if row.checked {
                Image(systemName: "checkmark").font(.system(size: 12, weight: .semibold))
            }
        }
        .foregroundStyle(isHighlighted ? AnyShapeStyle(Color.white) : AnyShapeStyle(.primary))
        .padding(.horizontal, 10)
        .frame(height: PaletteMetrics.rowHeight - 2)
        .background(isHighlighted ? Color.accentColor : .clear,
                    in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .frame(height: PaletteMetrics.rowHeight)
        .contentShape(Rectangle())
        .onTapGesture { state.highlighted = index; state.run(row) }
        .onHover { if $0 { state.highlighted = index } }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(row.title)
        .accessibilityAddTraits(isHighlighted ? [.isButton, .isSelected] : .isButton)
    }

    private var footer: some View {
        VStack(spacing: 0) {
            Divider().opacity(0.6)
            HStack(spacing: 6) {
                Spacer()
                Text("Change Keybinding")
                Keycap("⌘↩")
                Text("Action").padding(.leading, 8)
                Keycap("↩")
            }
            .font(.system(size: 12))
            .foregroundStyle(.secondary)
            .padding(.horizontal, 12)
            .frame(maxHeight: .infinity)
        }
        .frame(height: PaletteMetrics.footerHeight)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Change Keybinding ⌘↩, Action ↩")
    }
}

private struct Keycap: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View {
        Text(text)
            .font(.system(size: 11, weight: .medium))
            .padding(.horizontal, 5)
            .frame(height: 16)
            .overlay(RoundedRectangle(cornerRadius: 4, style: .continuous)
                .strokeBorder(Color.secondary.opacity(0.45), lineWidth: 1))
    }
}
#endif
