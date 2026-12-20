#if os(macOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreWorkbench

/// Rex's full-height sidebar, measured on Rex 1.0.1 (interaction
/// inventory, Scenarios 1, 2 and 6). The top row holds Activity, Command
/// Palette and New Tab right of the traffic lights (Hide Sidebar is the
/// window's own button, so it stays put when the sidebar hides); the list
/// groups Session → Tab; the footer has Filter Hosts, New Session and Add
/// Remote Host.
struct ShellSidebar: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme

    var body: some View {
        VStack(spacing: 0) {
            Color.clear
                .frame(height: SidebarMetrics.topRowHeight)
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    if model.connected { content } else { disconnectedRow }
                }
                .padding(.bottom, 12)
            }
            .koreScrollEdgeSoft(.vertical)
            .contextMenu { SidebarMenus.EmptySidebar(session: model.selectedSession) }
            .accessibilityLabel(Text("Tabs"))
            SidebarFooter()
                .frame(height: SidebarMetrics.footerHeight)
        }
        .frame(maxHeight: .infinity)
        // The top row is drawn over the list: the list's scroll view
        // reaches up under the titlebar, and anything below it in z-order
        // there never gets the mouse (AX hit-testing found the scroll
        // area at the buttons' points).
        .overlay(alignment: .top) {
            SidebarTopRow()
                .frame(height: SidebarMetrics.topRowHeight)
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text("Sidebar Tabs"))
    }

    private var disconnectedRow: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("No Server").font(.system(size: 12, weight: .semibold)).foregroundStyle(theme.secondaryText)
            Button("Connect…") { shell.showConnection = true }
                .koreGlassButton()
        }
        .padding(.horizontal, 16)
        .padding(.top, 11)
    }

    @ViewBuilder private var content: some View {
        // Rex shows no host header for a single host; Kore connects to one
        // server at a time, so the header only appears with more.
        if SidebarText.hostCount(model) > 1 {
            HostHeaderRow(host: model.host)
        }
        if shell.showsActivity {
            ActivityList()
        } else {
            let sessions = visibleSessions
            ForEach(Array(sessions.enumerated()), id: \.element) { index, session in
                SessionHeaderRow(session: session, first: index == 0)
                if !shell.collapsedSessions.contains(session) {
                    ForEach(visibleTabs(in: session), id: \.self) { id in
                        TabRow(blockID: id)
                    }
                }
            }
            if sessions.isEmpty {
                Text(shell.filterText.isEmpty ? "No Sessions" : "No Matching Tabs")
                    .font(.system(size: 12)).foregroundStyle(theme.tertiaryText)
                    .padding(.leading, 18).padding(.top, 11)
            }
        }
    }

    private var hostVisible: Bool {
        shell.hostScope == .all || model.host?.online != false
    }

    private var visibleSessions: [String] {
        guard hostVisible else { return [] }
        return model.sessions.filter { !visibleTabs(in: $0).isEmpty || shell.filterText.isEmpty }
    }

    private func visibleTabs(in session: String) -> [String] {
        let query = shell.filterText.trimmingCharacters(in: .whitespaces)
        let ids = model.tabs(in: session)
        guard !query.isEmpty else { return ids }
        let label = SidebarText.sessionLabel(session, in: model)
        return ids.filter { id in
            let block = model.block(id)
            return [SidebarText.tabTitle(block, fallback: id), label, block?.cwd ?? ""]
                .contains { $0.localizedCaseInsensitiveContains(query) }
        }
    }
}

/// Rex's sidebar geometry in points (window-relative, sidebar 240 wide).
enum SidebarMetrics {
    /// The list starts 38 pt below the window top (Rex AXScrollArea y=175
    /// in a window at y=137).
    static let topRowHeight: CGFloat = 38
    /// Footer from the list's end (849) to the window bottom (896).
    static let footerHeight: CGFloat = 47
    /// Top-row buttons: centre line 25 pt below the window top.
    static let topRowCenterY: CGFloat = 25
    /// Hide Sidebar: 413,150 30x25 in a window at 321,137.
    static let hideSidebarFrame = CGRect(x: 92, y: 13, width: 30, height: 25)
    /// Activity, Command Palette and New Tab: 30 wide, packed so New Tab
    /// ends at x=231 (522+30-321).
    static let topRowTrailing: CGFloat = 231
    static let topButtonWidth: CGFloat = 30
    /// Rows: 30 pt on a 32 pt pitch; the capsule is 222x32 at x+9.
    static let rowHeight: CGFloat = 30
    static let rowPitch: CGFloat = 32
    static let capsuleInset: CGFloat = 9
    static let capsuleHeight: CGFloat = 32
    static let capsuleRadius: CGFloat = 10
    /// Activity rows: 44 pt on a 46 pt pitch.
    static let activityRowHeight: CGFloat = 44
    /// Session header: 25 pt; 11 pt above the first, 7 pt between the last
    /// row of a session and the next header, 2 pt to the first row.
    static let headerHeight: CGFloat = 25
    static let firstHeaderTop: CGFloat = 11
    static let headerGap: CGFloat = 5
}

/// What the sidebar and the window title call a tab, a session and a host.
@MainActor
enum SidebarText {
    /// Rex's tab title: the program's title when it set one, otherwise
    /// "<process> <cwd>" ("zsh ~/Downloads").
    static func tabTitle(_ block: KoreBlock?, fallback: String) -> String {
        guard let block else { return fallback }
        if let custom = block.customTitle, !custom.isEmpty { return custom }
        if let agent = block.agent?.title, !agent.isEmpty { return agent }
        // A v2.0 block's title defaults to its name; only a title the
        // program set (OSC 0/2) differs from it.
        if !block.title.isEmpty, block.title != block.name { return block.title }
        let process = block.agent?.fgProcess ?? block.fgProcess ?? ""
        let cwd = PaneTitle.cwd(block) ?? ""
        let text = [process, cwd].filter { !$0.isEmpty }.joined(separator: " ")
        if !text.isEmpty { return text }
        return block.name.isEmpty ? fallback : block.name
    }

    /// Rex shows the session's name ("kore-cmp"), never its id. A v2.0
    /// session holds one block whose name is the session's name.
    static func sessionLabel(_ session: String, in model: WorkspaceModel) -> String {
        if let name = model.blocks.first(where: { $0.sessionID == session && !$0.name.isEmpty })?.name {
            return name
        }
        return session.hasPrefix("session:") ? String(session.dropFirst("session:".count)) : session
    }

    /// "<focused tab title> - <session label>", Rex's window title.
    static func windowTitle(_ model: WorkspaceModel) -> String {
        guard model.connected, let id = model.selectedBlock, let block = model.block(id) else { return "Kore" }
        return "\(tabTitle(block, fallback: id)) - \(sessionLabel(block.sessionID, in: model))"
    }

    static func hostCount(_ model: WorkspaceModel) -> Int { model.host == nil ? 0 : 1 }
}

// MARK: Top row

/// Activity, Command Palette and New Tab (Rex's Tab Buttons, each one can
/// be hidden from Customize View > Tab Buttons).
///
/// The row has no drag view of its own: it lies in the window's
/// transparent titlebar, which already drags the window from any point no
/// control takes. A drag view under the buttons (an AppKit
/// `mouseDownCanMoveWindow` view, or SwiftUI's `WindowDragGesture`) eats
/// their mouse-down, which is why real clicks used to do nothing.
private struct SidebarTopRow: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @ObservedObject private var actions = WorkspaceActions.shared
    @AppStorage(SidebarTabButtons.activityKey) private var showActivity = true
    @AppStorage(SidebarTabButtons.paletteKey) private var showPalette = true
    @AppStorage(SidebarTabButtons.newTabKey) private var showNewTab = true

    var body: some View {
        ZStack(alignment: .topLeading) {
            Color.clear
            ForEach(Array(buttons.enumerated()), id: \.element.id) { index, button in
                let right = SidebarMetrics.topRowTrailing - CGFloat(buttons.count - 1 - index) * SidebarMetrics.topButtonWidth
                ToolbarIconButton(symbol: button.symbol, title: button.label, tooltip: button.tooltip,
                                  width: SidebarMetrics.topButtonWidth, height: button.height,
                                  value: button.value, action: button.action)
                    .disabled(!button.enabled)
                    .position(x: right - SidebarMetrics.topButtonWidth / 2, y: SidebarMetrics.topRowCenterY)
            }
        }
    }

    private struct Item: Identifiable {
        let id: String, symbol: String, label: String, tooltip: String
        let height: CGFloat, value: String?, enabled: Bool
        let action: () -> Void
    }

    private var buttons: [Item] {
        var items: [Item] = []
        let activity = shell.showsActivity
        if showActivity {
            items.append(Item(id: "activity", symbol: activity ? "bolt.horizontal.fill" : "bolt.horizontal",
                              label: "Activity",
                              tooltip: actions.tooltip(activity ? "Show All Tabs" : "Show Activity",
                                                       action: "client.sidebar.activity.toggle"),
                              height: 26, value: activity ? "On" : "Off", enabled: true) {
                WorkspaceActions.shared.perform("client.sidebar.activity.toggle")
            })
        }
        if showPalette {
            items.append(Item(id: "palette", symbol: "command", label: "Command Palette",
                              tooltip: actions.tooltip("Command Palette", action: "client.palette.toggle"),
                              height: 24, value: nil, enabled: true) {
                WorkspaceActions.shared.perform("client.palette.toggle")
            })
        }
        if showNewTab {
            items.append(Item(id: "newtab", symbol: "plus", label: "New Tab",
                              tooltip: actions.tooltip("New Tab", action: "client.tab.new"),
                              height: 26, value: nil, enabled: model.connected) {
                WorkspaceActions.shared.perform("client.tab.new")
            })
        }
        return items
    }
}

/// Rex's Hide Sidebar / Show Sidebar button: beside the traffic lights at
/// 413,150 30x25, the same place whether the sidebar shows or not.
struct SidebarToggleButton: View {
    @EnvironmentObject private var shell: ShellState
    @ObservedObject private var actions = WorkspaceActions.shared

    var body: some View {
        let title = shell.sidebarVisible ? "Hide Sidebar" : "Show Sidebar"
        ToolbarIconButton(symbol: "sidebar.left", title: title,
                          tooltip: actions.tooltip(title, action: "client.sidebar.toggle"),
                          width: SidebarMetrics.hideSidebarFrame.width,
                          height: SidebarMetrics.hideSidebarFrame.height) {
            WorkspaceActions.shared.perform("client.sidebar.toggle")
        }
    }
}

/// The keys of Customize View > Tab Buttons (Rex's top-row buttons).
enum SidebarTabButtons {
    static let activityKey = "kore.sidebar.tabButtons.activity"
    static let paletteKey = "kore.sidebar.tabButtons.palette"
    static let newTabKey = "kore.sidebar.tabButtons.newTab"
}

/// An icon button of the sidebar chrome, with Rex's tooltip (text and
/// shortcut, below the button after about 1.5 s). It has no hover look,
/// as in Rex.
struct ToolbarIconButton: View {
    @Environment(\.koreTheme) private var theme
    let symbol: String
    let title: String
    var tooltip: String? = nil
    var width: CGFloat = 28
    var height: CGFloat = 26
    var value: String? = nil
    var symbolSize: CGFloat = 14
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: symbolSize, weight: .regular))
                .frame(width: width, height: height)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(theme.secondaryText)
        .frame(width: width, height: height)
        .rexTooltip(tooltip ?? title)
        .accessibilityLabel(Text(title))
        .modifier(OptionalAccessibilityValue(value: value))
    }
}

private struct OptionalAccessibilityValue: ViewModifier {
    let value: String?
    func body(content: Content) -> some View {
        if let value { content.accessibilityValue(Text(value)) } else { content }
    }
}

// MARK: Footer

/// Filter Hosts (opens the hosts popover and turns the footer into a
/// Filter field), New Session and Add Remote Host.
private struct SidebarFooter: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    @ObservedObject private var actions = WorkspaceActions.shared
    @FocusState private var filterFocused: Bool

    var body: some View {
        HStack(spacing: 3) {
            ToolbarIconButton(symbol: "line.3.horizontal.decrease", title: "Filter Hosts",
                              width: 32, height: 24) {
                shell.hostsPopover.toggle()
                shell.filterActive = true
            }
            .popover(isPresented: $shell.hostsPopover, arrowEdge: .top) { HostsFilterPopover() }
            if shell.filterActive {
                filterField
            } else {
                Spacer(minLength: 0)
                ToolbarIconButton(symbol: "plus.square.on.square", title: "New Session",
                                  tooltip: actions.tooltip("New Session", action: "session.new"),
                                  width: 26, height: 18, symbolSize: 13) {
                    Task { await shell.newSession(model) }
                }
                .disabled(!model.connected)
                ToolbarIconButton(symbol: "network", title: "Add Remote Host", width: 26, height: 19,
                                  symbolSize: 13) {
                    WorkspaceActions.shared.perform("client.host.add")
                }
            }
        }
        .padding(.leading, 9)
        .padding(.trailing, 11)
        .frame(height: 44)
        .padding(.bottom, 3)
        .onChange(of: shell.filterActive) { _, active in if active { filterFocused = true } }
    }

    private var filterField: some View {
        HStack(spacing: 4) {
            TextField("Filter", text: $shell.filterText)
                .textFieldStyle(.plain)
                .font(.system(size: 12))
                .focused($filterFocused)
                .onSubmit {}
                .onExitCommand { closeFilter() }
            Button { closeFilter() } label: {
                Image(systemName: "xmark.circle.fill").font(.system(size: 11))
            }
            .buttonStyle(.plain)
            .foregroundStyle(theme.tertiaryText)
            .accessibilityLabel(Text("Clear Filter"))
        }
        .padding(.horizontal, 8)
        .frame(height: 24)
        .background(RoundedRectangle(cornerRadius: 7, style: .continuous).fill(Color.primary.opacity(0.05)))
    }

    private func closeFilter() {
        shell.filterText = ""
        shell.filterActive = false
        shell.hostsPopover = false
    }
}

/// Rex's hosts popover: All Hosts ✓ / Online Hosts, then This Mac.
private struct HostsFilterPopover: View {
    @EnvironmentObject private var shell: ShellState

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            row("All Hosts", checked: shell.hostScope == .all) { shell.hostScope = .all }
            row("Online Hosts", checked: shell.hostScope == .online) { shell.hostScope = .online }
            Divider().padding(.vertical, 4)
            // Rex lists the local Mac as a host; Kore has no local host yet.
            row("This Mac", checked: true, enabled: false) {}
        }
        .padding(6)
        .frame(width: 170)
    }

    private func row(_ title: String, checked: Bool, enabled: Bool = true, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 6) {
                Image(systemName: "checkmark").opacity(checked ? 1 : 0).font(.system(size: 11, weight: .semibold))
                Text(title).font(.system(size: 13))
                Spacer()
            }
            .padding(.horizontal, 6)
            .frame(height: 22)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(!enabled)
        .opacity(enabled ? 1 : 0.5)
    }
}

// MARK: Rows

private struct HostHeaderRow: View {
    @Environment(\.koreTheme) private var theme
    let host: KoreHost?

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "desktopcomputer").font(.system(size: 11)).foregroundStyle(theme.secondaryText)
            Text(name).font(.system(size: 11, weight: .semibold)).foregroundStyle(theme.secondaryText).lineLimit(1)
            Circle().fill(host?.online == false ? Color.secondary : Color.green).frame(width: 6, height: 6)
            Spacer()
        }
        .padding(.horizontal, 18)
        .frame(height: 22)
        .padding(.top, 8)
    }

    private var name: String {
        guard let host else { return "Server" }
        return host.label.isEmpty ? host.hostname : host.label
    }
}

/// A session header: the session's name, with New Tab and Collapse on
/// hover. A click anywhere on it collapses or expands the session.
private struct SessionHeaderRow: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let session: String
    let first: Bool
    @State private var hovering = false

    var body: some View {
        let collapsed = shell.collapsedSessions.contains(session)
        let label = SidebarText.sessionLabel(session, in: model)
        let help = collapsed ? "Expand Session" : "Collapse Session"
        HStack(spacing: 2) {
            Text(label)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(theme.secondaryText)
                .lineLimit(1)
                .padding(.leading, 8)
            Spacer(minLength: 0)
            ToolbarIconButton(symbol: "plus", title: "New Tab", width: 22, height: 16, symbolSize: 11) {
                model.select(session: session)
                WorkspaceActions.shared.perform("client.tab.new")
            }
            .disabled(!model.connected)
            .opacity(hovering ? 1 : 0)
            ToolbarIconButton(symbol: "chevron.down", title: help, width: 22, height: 22, symbolSize: 10) {
                shell.toggleCollapsed(session)
            }
            .rotationEffect(.degrees(collapsed ? -90 : 0))
            .opacity(hovering || collapsed ? 1 : 0)
        }
        .frame(height: SidebarMetrics.headerHeight)
        .contentShape(Rectangle())
        .onTapGesture { shell.toggleCollapsed(session) }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text(label))
        .accessibilityHint(Text(help))
        .padding(.leading, 10)
        .padding(.trailing, 14)
        .onHover { hovering = $0 }
        .padding(.top, first ? SidebarMetrics.firstHeaderTop : SidebarMetrics.headerGap)
        .padding(.bottom, 2)
        .contextMenu { SidebarMenus.SessionHeader(session: session) }
    }
}

/// A tab row: glyph and one "<process> <cwd>" title in a 222x32 capsule.
/// Hover shows a capsule, a Close Tab button and, after about 2 s, a
/// preview with the full title. The selected row is a glass capsule.
struct TabRow: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let blockID: String
    var twoLine = false
    @State private var hovering = false

    var body: some View {
        let block = model.block(blockID)
        let selected = model.selectedBlock == blockID
        let title = SidebarText.tabTitle(block, fallback: blockID)
        let state = ActivityState(block: block)
        HStack(spacing: 6) {
            Image(systemName: PaneTitle.glyph(block))
                .font(.system(size: 12))
                .foregroundStyle(theme.secondaryText)
                .frame(width: 16, height: 16)
            VStack(alignment: .leading, spacing: 1) {
                Text(title)
                    .font(.system(size: 13))
                    .foregroundStyle(theme.primaryText)
                    .lineLimit(1)
                    .truncationMode(.tail)
                if twoLine {
                    Text(subtitle(block, state: state))
                        .font(.system(size: 11))
                        .foregroundStyle(theme.secondaryText)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 2)
            if hovering {
                ToolbarIconButton(symbol: "xmark", title: "Close Tab",
                                  tooltip: "Close Tab", width: 16, height: 16, symbolSize: 9) {
                    model.select(block: blockID)
                    WorkspaceActions.shared.perform("client.tab.close")
                }
            } else if let state, state != .idle {
                ActivityBadge(state: state)
            }
        }
        .padding(.leading, 9)
        .padding(.trailing, 7)
        .frame(height: twoLine ? SidebarMetrics.activityRowHeight : SidebarMetrics.rowHeight)
        .background {
            RowCapsule(selected: selected, hovering: hovering)
                .padding(.vertical, -1)
        }
        .contentShape(Rectangle())
        .onTapGesture {
            if let session = block?.sessionID, session != model.selectedSession { model.select(session: session) }
            model.select(block: blockID)
        }
        .rexPreview(title)
        .onHover { hovering = $0 }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(Text(title))
        .accessibilityValue(Text(state?.title ?? ""))
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
        .padding(.horizontal, SidebarMetrics.capsuleInset)
        .padding(.bottom, SidebarMetrics.rowPitch - SidebarMetrics.rowHeight)
        .contextMenu { SidebarMenus.TabRow(blockID: blockID) }
    }

    private func subtitle(_ block: KoreBlock?, state: ActivityState?) -> String {
        let session = block.map { SidebarText.sessionLabel($0.sessionID, in: model) } ?? ""
        return [session, state?.title ?? ""].filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

/// The row capsule: real Liquid Glass for the selected row on macOS 26 in
/// Glass style, a flat fill otherwise; a faint fill under the pointer.
private struct RowCapsule: View {
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorScheme) private var scheme
    let selected: Bool
    let hovering: Bool

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: SidebarMetrics.capsuleRadius, style: .continuous)
        if selected {
            if style == .glass, !reduceTransparency, #available(macOS 26.0, *) {
                Color.clear.glassEffect(.regular, in: shape)
            } else {
                shape.fill(ShellColors.selectedRow(scheme))
            }
        } else if hovering {
            shape.fill(scheme == .dark ? Color.white.opacity(0.06) : Color.black.opacity(0.045))
        }
    }
}

/// Rex's activity priority order: Blocked, Error, Done, Working, Idle
/// (`ActivityPriorityOrder`).
enum ActivityState: Int, Comparable, CaseIterable {
    case blocked, error, done, working, idle

    init?(block: KoreBlock?) {
        switch block?.agent?.activity?.lowercased() {
        case "blocked", "waiting", "needs_input": self = .blocked
        case "error", "failed": self = .error
        case "done", "finished", "complete": self = .done
        case "working", "running", "busy", "thinking": self = .working
        case "idle": self = .idle
        default: return nil
        }
    }

    static func < (a: Self, b: Self) -> Bool { a.rawValue < b.rawValue }

    var title: String {
        switch self {
        case .blocked: return "Blocked"
        case .error: return "Error"
        case .done: return "Done"
        case .working: return "Working"
        case .idle: return "Idle"
        }
    }
}

struct ActivityBadge: View {
    let state: ActivityState
    var body: some View {
        switch state {
        case .working:
            ProgressView().controlSize(.mini).help("Working")
        case .done:
            Circle().fill(Color.accentColor).frame(width: 7, height: 7).help("Done")
        default:
            Text(state.title)
                .font(.system(size: 10, weight: .semibold))
                .padding(.horizontal, 6).padding(.vertical, 1)
                .background(state == .blocked ? Color.orange.opacity(0.2) : Color.red.opacity(0.18), in: Capsule())
                .foregroundStyle(state == .blocked ? Color.orange : Color.red)
        }
    }
}

/// The Activity view: every tab grouped by state under 25 pt headers, in
/// Rex's priority order, with two-line 44 pt rows. Tabs that report no
/// state count as Idle.
private struct ActivityList: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme

    var body: some View {
        let items = model.tabOrder.map { id in (id, ActivityState(block: model.block(id)) ?? .idle) }
        let groups = ActivityState.allCases.filter { state in items.contains { $0.1 == state } }
        if items.isEmpty {
            Text("No Activity").font(.system(size: 12)).foregroundStyle(theme.tertiaryText)
                .padding(.leading, 18).padding(.top, SidebarMetrics.firstHeaderTop)
        }
        ForEach(Array(groups.enumerated()), id: \.element) { index, state in
            let key = "activity:\(state.title)"
            ActivityGroupHeader(title: state.title, key: key, first: index == 0)
            if !shell.collapsedSessions.contains(key) {
                ForEach(items.filter { $0.1 == state }.map(\.0), id: \.self) { id in
                    TabRow(blockID: id, twoLine: true)
                }
            }
        }
    }
}

private struct ActivityGroupHeader: View {
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let title: String
    let key: String
    let first: Bool
    @State private var hovering = false

    var body: some View {
        let collapsed = shell.collapsedSessions.contains(key)
        let help = collapsed ? "Expand Session" : "Collapse Session"
        HStack(spacing: 2) {
            Text(title).font(.system(size: 12, weight: .semibold)).foregroundStyle(theme.secondaryText)
                .padding(.leading, 8)
            Spacer(minLength: 0)
            ToolbarIconButton(symbol: "chevron.down", title: help, width: 22, height: 22, symbolSize: 10) {
                shell.toggleCollapsed(key)
            }
            .rotationEffect(.degrees(collapsed ? -90 : 0))
            .opacity(hovering || collapsed ? 1 : 0)
        }
        .frame(height: SidebarMetrics.headerHeight)
        .contentShape(Rectangle())
        .onTapGesture { shell.toggleCollapsed(key) }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text(title))
        .accessibilityHint(Text(help))
        .padding(.leading, 10)
        .padding(.trailing, 14)
        .onHover { hovering = $0 }
        .padding(.top, first ? SidebarMetrics.firstHeaderTop : SidebarMetrics.headerGap)
        .padding(.bottom, 2)
    }
}
#endif
