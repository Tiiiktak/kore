#if os(macOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreWorkbench

/// Web-style left sidebar (`v2/web/src/components/shell/Sidebar.tsx`, `264pt` resizable `228..420pt`,
/// collapsible `⌘B`) rendered in official Apple Liquid Glass (`GlassEffectContainer`, `.koreGlassSurface`)
/// with clean macOS 15 & Classic fallbacks and ZERO overlap with macOS window traffic lights.
struct ShellSidebar: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var isRightDocked: Bool = false

    @State private var showServerMenu = false
    @State private var showPinProjectPopover = false
    @State private var pinProjectPath = "~"
    @Namespace private var modePillNS
    @Namespace private var activeTabNS

    private var needsYou: Bool {
        model.tabOrder.contains { tab in
            let st = ActivityState(window: model.window(tab), in: model)
            return st == .blocked || st == .error
        }
    }

    private var doneSomewhere: Bool {
        model.tabOrder.contains { tab in
            ActivityState(window: model.window(tab), in: model) == .done
        }
    }

    private var activityAttentionCount: Int {
        model.tabOrder.reduce(0) { acc, tab in
            let st = ActivityState(window: model.window(tab), in: model)
            let urgent = (st == .blocked || st == .error || model.tabHasUnread(tab))
            return acc + (urgent ? 1 : 0)
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            // 1. Single-row Rex/Antigravity top bar aligned directly beside macOS traffic lights (zero wasted top band!)
            topBarRow
                .frame(height: 44)
                .background(WindowDragArea())

            // 2. Compact Host Switcher + Search Row
            hostAndSearchRow
                .padding(.horizontal, 10)
                .padding(.bottom, 6)

            // 3. Filter & Grouping Bar (工作区 | 活动 | 项目 + Quick Files/Browser/Host/Pin icons)
            filterControlsRow
                .padding(.horizontal, 10)
                .padding(.bottom, 5)

            // 4. Main Scrollable List
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 2) {
                    if !model.connected {
                        disconnectedPrompt
                    } else {
                        switch shell.sidebarMode {
                        case .workspace:
                            workspaceTreeList
                        case .activity:
                            ActivityList(query: shell.filterText, activeTabNS: activeTabNS)
                        case .project:
                            ProjectGroupedList(query: shell.filterText)
                        }
                    }
                }
                .padding(.top, 2)
                .padding(.bottom, 12)
            }
            .koreScrollEdgeSoft(.vertical)
            .contextMenu { SidebarMenus.EmptySidebar(session: model.selectedSession) }
            .accessibilityLabel(Text(ShellL10n.tr("shell.sidebar.a11y.list")))

            // 5. Bottom Footer Bar: 设置 + 主机 + Live Health Capsule
            WebStyleSidebarFooter()
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
        }
        .frame(maxHeight: .infinity)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text(ShellL10n.tr("shell.sidebar.a11y.tabs")))
    }

    // MARK: - 1. Single-Row Top Bar (Traffic Lights + ◫   ⊞ ⌘ +)

    private var topBarRow: some View {
        HStack(spacing: 2) {
            if !isRightDocked {
                // Exact clearance for macOS traffic lights (`x: 18..80`, center `y = 26`).
                Color.clear.frame(width: 82, height: 1)
            } else {
                Color.clear.frame(width: 10, height: 1)
            }

            SidebarTopIconButton(
                symbol: "sidebar.leading",
                active: false,
                tooltip: ShellL10n.tr("shell.sidebar.a11y.hide"),
                shortcut: "⌘B"
            ) {
                WorkspaceActions.shared.perform("client.sidebar.toggle")
            }

            Spacer(minLength: 4)

            SidebarTopIconButton(
                symbol: "square.grid.2x2",
                active: shell.mainView == .overview,
                badgeDot: needsYou ? Color.orange : (doneSomewhere ? Color.green : nil),
                tooltip: ShellL10n.tr("shell.toolbar.overview")
            ) {
                withAnimation(reduceMotion ? nil : .spring(response: 0.24, dampingFraction: 0.86)) {
                    shell.mainView = shell.mainView == .overview ? .workspace : .overview
                }
            }

            SidebarTopIconButton(
                symbol: "command",
                active: shell.paletteVisible,
                tooltip: ShellL10n.tr("shell.toolbar.palette"),
                shortcut: "⌘K"
            ) {
                WorkspaceActions.shared.perform("client.palette.toggle")
            }

            SidebarTopIconButton(
                symbol: "plus",
                active: shell.showNewTerminalPopover,
                tooltip: ShellL10n.tr("shell.toolbar.new_terminal"),
                shortcut: "⌘N",
                disabled: !model.connected
            ) {
                shell.newTerminalDefaultCwd = nil
                shell.showNewTerminalPopover.toggle()
            }
            .popover(isPresented: $shell.showNewTerminalPopover, arrowEdge: .bottom) {
                NewTerminalPopoverView(defaultCwd: shell.newTerminalDefaultCwd) {
                    shell.showNewTerminalPopover = false
                }
                .environment(\.koreInsideGlassSurface, true)
                .environmentObject(model)
                .environmentObject(shell)
            }
        }
        .padding(.trailing, 8)
        .padding(.top, 6)
    }

    // MARK: - 2. Compact Host Switcher + Search Row

    private var hostAndSearchRow: some View {
        HStack(spacing: 6) {
            Button {
                showServerMenu.toggle()
            } label: {
                HStack(spacing: 5) {
                    KoreLogoMark(size: 15)
                    if let activeName = activeHostLabel {
                        Text(activeName)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(theme.primaryText)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    } else {
                        Text("kore")
                            .font(.system(size: 12, weight: .semibold, design: .monospaced))
                            .foregroundStyle(theme.primaryText)
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                    Image(systemName: "chevron.down")
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(theme.tertiaryText)
                }
                .padding(.horizontal, 8)
                .frame(height: 27)
                .background(ShellColors.chromeControl(scheme), in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(SidebarPressableButtonStyle())
            .layoutPriority(1)
            .popover(isPresented: $showServerMenu, arrowEdge: .bottom) {
                ServerProfileMenuPopover(isPresented: $showServerMenu)
                    .environment(\.koreInsideGlassSurface, true)
                    .environmentObject(model)
                    .environmentObject(shell)
            }
            .help(ShellL10n.tr("sidebar.server.switch"))

            HStack(spacing: 5) {
                Image(systemName: "magnifyingglass")
                    .font(.system(size: 11))
                    .foregroundStyle(theme.tertiaryText)
                TextField(ShellL10n.tr("sidebar.search.placeholder"), text: $shell.filterText)
                    .textFieldStyle(.plain)
                    .font(.system(size: 11.5))
                    .foregroundStyle(theme.primaryText)
                if !shell.filterText.isEmpty {
                    Button {
                        shell.filterText = ""
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .font(.system(size: 11))
                            .foregroundStyle(theme.tertiaryText)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(Text(ShellL10n.tr("sidebar.search.clear")))
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 27)
            .frame(minWidth: 68, maxWidth: .infinity)
            .background(ShellColors.fieldSurface(scheme), in: Capsule())
            .overlay(
                Capsule()
                    .strokeBorder(ShellColors.cardBorder(scheme).opacity(0.6), lineWidth: 0.5)
            )
        }
    }

    private var activeHostLabel: String? {
        model.friendlyHostLabel(for: nil)
    }

    // MARK: - 3. Filter, Grouping & Quick Tools Bar

    private var filterControlsRow: some View {
        HStack(spacing: 4) {
            HStack(spacing: 1) {
                modeSegment(.workspace, title: ShellL10n.tr("sidebar.mode.workspace"), badge: false)
                modeSegment(.activity, title: ShellL10n.tr("sidebar.mode.activity"), badge: activityAttentionCount > 0)
                modeSegment(.project, title: ShellL10n.tr("sidebar.mode.project"), badge: false)
            }
            .padding(2)
            .background(
                ShellColors.chromeControl(scheme),
                in: Capsule()
            )

            Spacer(minLength: 2)

            // Quick polymorphic panel launcher menu (split right/down, new tab, or floating File / Browser / Terminal)
            Menu {
                let cwd = model.selectedBlock.flatMap { PaneTitle.cwd(model.block($0)) } ?? "~"
                Button {
                    shell.openFiles(path: cwd, in: model, asNewTab: false)
                } label: {
                    Label(ShellL10n.tr("panel.action.split_right_file"), systemImage: "folder")
                }
                Button {
                    shell.openBrowser(in: model, asNewTab: false)
                } label: {
                    Label(ShellL10n.tr("panel.action.split_right_browser"), systemImage: "globe")
                }
                Divider()
                Button {
                    Task {
                        shell.mainView = .workspace
                        _ = await model.splitBlock(nil, direction: .vertical, side: .after, flavor: .file, panelConfig: ["path": .string(cwd)])
                    }
                } label: {
                    Label(ShellL10n.tr("panel.action.split_down_file"), systemImage: "rectangle.split.1x2")
                }
                Button {
                    Task {
                        shell.mainView = .workspace
                        _ = await model.splitBlock(nil, direction: .vertical, side: .after, flavor: .browser)
                    }
                } label: {
                    Label(ShellL10n.tr("panel.action.split_down_browser"), systemImage: "rectangle.split.1x2")
                }
                Divider()
                Button {
                    shell.openFiles(path: cwd, in: model, asNewTab: true)
                } label: {
                    Label(ShellL10n.tr("panel.action.new_tab_file"), systemImage: "folder.badge.plus")
                }
                Button {
                    shell.openBrowser(in: model, asNewTab: true)
                } label: {
                    Label(ShellL10n.tr("panel.action.new_tab_browser"), systemImage: "globe.badge.chevron.backward")
                }
                Divider()
                Button {
                    Task {
                        shell.mainView = .workspace
                        _ = await model.createFloatingPanel(flavor: .file, panelConfig: ["path": .string(cwd)])
                    }
                } label: {
                    Label(ShellL10n.tr("panel.action.float_file"), systemImage: "macwindow.on.rectangle")
                }
                Button {
                    Task {
                        shell.mainView = .workspace
                        _ = await model.createFloatingPanel(flavor: .browser)
                    }
                } label: {
                    Label(ShellL10n.tr("panel.action.float_browser"), systemImage: "macwindow.on.rectangle")
                }
            } label: {
                Image(systemName: "plus.rectangle.on.rectangle")
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(model.connected ? theme.secondaryText : theme.tertiaryText.opacity(0.45))
                    .frame(width: 24, height: 24)
                    .background(ShellColors.chromeControl(scheme), in: Circle())
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            .disabled(!model.connected)
            .help(ShellL10n.tr("panel.menu.add_panel"))

            if model.hosts.count > 1 {
                Menu {
                    Button {
                        shell.selectedHostFilter = nil
                    } label: {
                        HStack {
                            Text(ShellL10n.tr("sidebar.filter.all_hosts", model.tabOrder.count))
                            if shell.selectedHostFilter == nil { Image(systemName: "checkmark") }
                        }
                    }
                    Divider()
                    ForEach(KoreHostDirectory.ordered(model.hosts, active: model.activeHostID)) { host in
                        Button {
                            shell.selectedHostFilter = host.id
                            if model.activeHostID != host.id {
                                Task { await model.connect(toHost: host.id) }
                            }
                        } label: {
                            HStack {
                                Text(host.label)
                                if shell.selectedHostFilter == host.id { Image(systemName: "checkmark") }
                            }
                        }
                    }
                } label: {
                    Image(systemName: "server.rack")
                        .font(.system(size: 11))
                        .foregroundStyle(shell.selectedHostFilter != nil ? Color.accentColor : theme.secondaryText)
                        .frame(width: 24, height: 24)
                        .background(
                            Color.primary.opacity(shell.selectedHostFilter != nil ? 0.10 : 0.04),
                            in: Circle()
                        )
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .help(ShellL10n.tr("sidebar.filter.by_host"))
            }

            SidebarCompactToolButton(
                symbol: "folder.badge.plus",
                active: showPinProjectPopover,
                help: ShellL10n.tr("sidebar.pin.title")
            ) {
                pinProjectPath = "~"
                showPinProjectPopover.toggle()
            }
            .popover(isPresented: $showPinProjectPopover, arrowEdge: .bottom) {
                VStack(alignment: .leading, spacing: 8) {
                    Text(ShellL10n.tr("sidebar.pin.title"))
                        .font(.system(size: 12, weight: .semibold))
                    HStack(spacing: 6) {
                        TextField("/path/to/project", text: $pinProjectPath)
                            .textFieldStyle(.plain)
                            .font(.system(size: 12, design: .monospaced))
                            .padding(.horizontal, 8)
                            .frame(height: 28)
                            .background(Color.primary.opacity(0.06), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                            .onSubmit { submitPinProject() }
                        Button(ShellL10n.tr("sidebar.pin.add")) { submitPinProject() }
                            .koreGlassButton(prominent: true)
                            .controlSize(.small)
                    }
                }
                .padding(12)
                .frame(width: 260)
            }
        }
    }

    private func modeSegment(_ mode: ShellState.SidebarMode, title: String, badge: Bool) -> some View {
        let active = shell.sidebarMode == mode
        let isEnglish = ShellL10n.activeLanguageCode == "en"
        return Button {
            withAnimation(reduceMotion ? nil : .spring(response: 0.24, dampingFraction: 0.84)) {
                shell.sidebarMode = mode
            }
        } label: {
            HStack(spacing: 3) {
                Text(title)
                    .font(.system(size: isEnglish ? 10.5 : 11, weight: active ? .semibold : .medium))
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                if badge {
                    Circle()
                        .fill(Color.orange)
                        .frame(width: 4.5, height: 4.5)
                }
            }
            .padding(.horizontal, isEnglish ? 6 : 7)
            .frame(height: 22)
            .foregroundStyle(active ? theme.primaryText : theme.secondaryText)
            .background {
                if active {
                    Capsule()
                        .fill(ShellColors.selectedRow(scheme))
                        .overlay(Capsule().strokeBorder(ShellColors.selectedRowBorder(scheme), lineWidth: 0.5))
                        .matchedGeometryEffect(id: "sidebar-mode-pill", in: modePillNS)
                }
            }
            .contentShape(Capsule())
        }
        .buttonStyle(SidebarPressableButtonStyle())
    }

    private func submitPinProject() {
        let trimmed = pinProjectPath.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        model.pinProject(hostID: model.activeHostID ?? model.host?.hostID ?? "local", path: trimmed)
        shell.sidebarMode = .project
        showPinProjectPopover = false
    }

    // MARK: - 5. Unified 4-Level Workspace Tree (Host Node → Session → Tab → Panel)

    @ViewBuilder
    private var workspaceTreeList: some View {
        let sessions = visibleSessions
        let activeNodeID = model.activeHostID ?? model.host?.hostID ?? "local"
        let activeNodeKey = "node:\(activeNodeID)"
        let activeNodeLabel = activeHostLabel ?? ShellL10n.tr("hierarchy.node.local")
        let activeNodeCollapsed = shell.collapsedSessions.contains(activeNodeKey)

        // Level 1: Active Host Node
        HostNodeHeaderRow(
            nodeKey: activeNodeKey,
            label: activeNodeLabel,
            sessionCount: sessions.count,
            online: model.connected,
            isActive: true,
            collapsed: activeNodeCollapsed,
            onToggle: { shell.toggleCollapsed(activeNodeKey) },
            onNewSession: { Task { await model.newSession() } }
        )

        if !activeNodeCollapsed {
            // Level 2: Sessions (Projects) under active Host Node
            ForEach(Array(sessions.enumerated()), id: \.element) { index, session in
                SessionHeaderRow(session: session, first: index == 0)
                    .padding(.leading, 6)
                if !shell.collapsedSessions.contains(session) {
                    // Level 3: Tabs (Windows) with Stacked Multi-Panel Icons (Level 4)
                    ForEach(visibleTabs(in: session), id: \.self) { tab in
                        TabRow(tab: tab, activeTabNS: activeTabNS)
                            .padding(.leading, 6)
                    }
                }
            }
            if sessions.isEmpty {
                VStack(spacing: 8) {
                    Text(shell.filterText.isEmpty ? ShellL10n.tr("sidebar.empty.sessions") : ShellL10n.tr("sidebar.empty.matches"))
                        .font(.system(size: 12))
                        .foregroundStyle(theme.tertiaryText)
                    if shell.filterText.isEmpty {
                        Button(ShellL10n.tr("workspace.empty.sessions.action")) {
                            shell.newTerminalDefaultCwd = nil
                            shell.showNewTerminalPopover = true
                        }
                        .koreGlassButton()
                        .controlSize(.small)
                    }
                }
                .frame(maxWidth: .infinity)
                .padding(.top, 18)
            }
        }

        // Other configured Host Nodes (1-click switch right inside the unified node tree)
        let otherHosts = KoreHostDirectory.ordered(model.hosts, active: model.activeHostID)
            .filter { $0.id != model.activeHostID }
        if !otherHosts.isEmpty {
            Divider()
                .opacity(0.35)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
            ForEach(otherHosts) { host in
                let isOnline = model.hostPool.state(for: host.id) == .connected
                HostNodeHeaderRow(
                    nodeKey: "node:\(host.id)",
                    label: host.label,
                    sessionCount: nil,
                    online: isOnline,
                    isActive: false,
                    collapsed: true,
                    onToggle: {
                        Task { await model.connect(toHost: host.id) }
                    },
                    onNewSession: nil
                )
            }
        }
    }

    private var disconnectedPrompt: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(ShellL10n.tr("sidebar.disconnected.title"))
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(theme.secondaryText)
            Text(ShellL10n.tr("sidebar.disconnected.desc"))
                .font(.system(size: 11))
                .foregroundStyle(theme.tertiaryText)
            Button(ShellL10n.tr("sidebar.disconnected.action")) { shell.showHostsManagerSheet = true }
                .koreGlassButton()
                .controlSize(.small)
        }
        .padding(.horizontal, 14)
        .padding(.top, 14)
    }

    private var visibleSessions: [String] {
        model.sessions.filter { !visibleTabs(in: $0).isEmpty || (shell.filterText.isEmpty && shell.selectedHostFilter == nil) }
    }

    private func tabMatchesHostFilter(_ window: KoreWindowView) -> Bool {
        guard let filterID = shell.selectedHostFilter else { return true }
        let focused = (window.focusedBlockID ?? window.blockIDs.first).flatMap(model.block)
        let isLocal = focused?.hostID.map { model.isLocalDaemonHostID($0) } ?? true
        if isLocal {
            return model.activeHostID == filterID
        }
        if let blockHostID = focused?.hostID {
            return blockHostID == filterID || model.hosts.first(where: { $0.id == filterID })?.hostID == blockHostID
        }
        return model.activeHostID == filterID
    }

    private func visibleTabs(in session: String) -> [KoreTabRef] {
        let query = shell.filterText.trimmingCharacters(in: .whitespaces)
        let windows = model.windows(in: session).filter { tabMatchesHostFilter($0) }
        let tabs = windows.map { KoreTabRef(sessionID: session, windowID: $0.windowID) }
        guard !query.isEmpty else { return tabs }
        let label = model.sessionLabel(session)
        return zip(tabs, windows).filter { _, window in
            let cwd = window.focusedBlockID.flatMap { model.block($0)?.cwd } ?? ""
            return [SidebarText.tabTitle(window, in: model), label, cwd]
                .contains { $0.localizedCaseInsensitiveContains(query) }
        }.map(\.0)
    }
}

// MARK: - ServerProfileMenu Popover

private struct ServerProfileMenuPopover: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    @Binding var isPresented: Bool

    @State private var adding = false
    @State private var url = "http://127.0.0.1:8198"
    @State private var token = ""
    @State private var name = ""
    @State private var connecting = false
    @State private var formError: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text(adding ? ShellL10n.tr("sidebar.server.connect_new") : ShellL10n.tr("sidebar.server.title"))
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)
                Spacer()
                if adding {
                    Button {
                        adding = false
                        formError = nil
                    } label: {
                        Image(systemName: "chevron.left")
                            .font(.system(size: 11, weight: .semibold))
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(theme.secondaryText)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)

            Divider().opacity(0.6)

            if !adding {
                ScrollView {
                    VStack(spacing: 3) {
                        if model.hosts.isEmpty {
                            Text(ShellL10n.tr("sidebar.server.empty"))
                                .font(.system(size: 11.5))
                                .foregroundStyle(theme.tertiaryText)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 14)
                        } else {
                            ForEach(KoreHostDirectory.ordered(model.hosts, active: model.activeHostID)) { profile in
                                let isCurrent = model.activeHostID == profile.id && model.connected
                                Button {
                                    isPresented = false
                                    if model.activeHostID != profile.id {
                                        Task { await model.connect(toHost: profile.id) }
                                    }
                                } label: {
                                    HStack(spacing: 8) {
                                        VStack(alignment: .leading, spacing: 1) {
                                            Text(profile.label)
                                                .font(.system(size: 12.5, weight: isCurrent ? .semibold : .regular))
                                                .foregroundStyle(theme.primaryText)
                                                .lineLimit(1)
                                            Text(profile.primaryEndpoint ?? "")
                                                .font(.system(size: 10.5, design: .monospaced))
                                                .foregroundStyle(theme.secondaryText)
                                                .lineLimit(1)
                                        }
                                        Spacer()
                                        if isCurrent {
                                            Image(systemName: "checkmark")
                                                .font(.system(size: 11, weight: .semibold))
                                                .foregroundStyle(Color.accentColor)
                                        }
                                    }
                                    .padding(.horizontal, 9)
                                    .padding(.vertical, 6)
                                    .background(
                                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                                            .fill(isCurrent ? Color.primary.opacity(0.08) : Color.clear)
                                    )
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                    .padding(6)
                }
                .frame(maxHeight: 200)

                Divider().opacity(0.6)

                VStack(spacing: 2) {
                    Button {
                        adding = true
                    } label: {
                        HStack(spacing: 7) {
                            Image(systemName: "plus")
                                .font(.system(size: 11, weight: .semibold))
                            Text(ShellL10n.tr("sidebar.server.connect_other"))
                                .font(.system(size: 12, weight: .medium))
                            Spacer()
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(theme.primaryText)

                    Button {
                        isPresented = false
                        shell.showHostsManagerSheet = true
                    } label: {
                        HStack(spacing: 7) {
                            Image(systemName: "qrcode")
                                .font(.system(size: 11, weight: .semibold))
                            Text(ShellL10n.tr("sidebar.server.manage"))
                                .font(.system(size: 12, weight: .medium))
                            Spacer()
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(theme.secondaryText)
                }
                .padding(6)
            } else {
                VStack(spacing: 8) {
                    TextField(ShellL10n.tr("sidebar.server.name_placeholder"), text: $name)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 12))
                    TextField(ShellL10n.tr("sidebar.server.url_placeholder"), text: $url)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 11.5, design: .monospaced))
                    SecureField("Bearer Token", text: $token)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 11.5, design: .monospaced))
                    if let formError {
                        Text(formError)
                            .font(.system(size: 11))
                            .foregroundStyle(.red)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    Button {
                        Task { await quickConnect() }
                    } label: {
                        Text(connecting ? ShellL10n.tr("sidebar.server.connecting") : ShellL10n.tr("sidebar.server.connect_save"))
                            .frame(maxWidth: .infinity)
                    }
                    .koreGlassButton(prominent: true)
                    .disabled(connecting || url.trimmingCharacters(in: .whitespaces).isEmpty)
                }
                .padding(12)
            }
        }
        .frame(width: 278)
    }

    private func quickConnect() async {
        formError = nil
        connecting = true
        defer { connecting = false }
        let trimmed = url.trimmingCharacters(in: .whitespacesAndNewlines)
        let err: String?
        if trimmed.lowercased().hasPrefix("kore://") {
            err = await model.pairAndConnect(uriString: trimmed, label: name.isEmpty ? nil : name)
        } else {
            err = await model.connectAndSave(urlString: trimmed, token: token, name: name)
        }
        if let err {
            formError = err
        } else {
            isPresented = false
        }
    }
}

// MARK: - Bottom Footer Bar (设置 + 主机 + Live Health Capsule)

private struct WebStyleSidebarFooter: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme

    @State private var footerWidth: CGFloat = 244

    private var healthInfo: (color: Color, label: String, compactLabel: String) {
        if !model.connected {
            return (.red, ShellL10n.tr("sidebar.health.disconnected"), ShellL10n.tr("sidebar.health.disconnected.compact"))
        }
        switch model.terminalState {
        case .open:
            if let rtt = model.terminalRTTms {
                return (.green, ShellL10n.tr("sidebar.health.connected_rtt", rtt), "\(rtt)ms")
            }
            return (.green, ShellL10n.tr("sidebar.health.connected"), ShellL10n.tr("sidebar.health.connected.compact"))
        case .connecting, .reconnecting:
            return (.orange, ShellL10n.tr("sidebar.health.reconnecting"), ShellL10n.tr("sidebar.health.reconnecting.compact"))
        case .failed:
            return (.red, ShellL10n.tr("sidebar.health.stream_failed"), ShellL10n.tr("sidebar.health.stream_failed.compact"))
        case .idle:
            return (.green, ShellL10n.tr("sidebar.health.connected"), ShellL10n.tr("sidebar.health.connected.compact"))
        }
    }

    var body: some View {
        let compactFooter = footerWidth < 264
        let iconOnlySettings = footerWidth < 224
        HStack(spacing: 6) {
            Button {
                WorkspaceActions.shared.perform("client.settings")
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: "gearshape")
                        .font(.system(size: 12))
                    if !iconOnlySettings {
                        Text(ShellL10n.tr("sidebar.footer.settings"))
                            .font(.system(size: 11.5, weight: .medium))
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                }
                .foregroundStyle(theme.secondaryText)
                .padding(.horizontal, iconOnlySettings ? 0 : 9)
                .frame(width: iconOnlySettings ? 26 : nil, height: 26)
                .background(ShellColors.chromeControl(scheme), in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(SidebarPressableButtonStyle())
            .layoutPriority(1)
            .help(ShellL10n.tr("shell.toolbar.settings"))

            Button {
                shell.openHostsCenter(tab: .hosts)
            } label: {
                Image(systemName: "server.rack")
                    .font(.system(size: 12))
                    .foregroundStyle(theme.secondaryText)
                    .frame(width: 26, height: 26)
                    .background(ShellColors.chromeControl(scheme), in: Circle())
                    .contentShape(Circle())
            }
            .buttonStyle(SidebarPressableButtonStyle())
            .help(ShellL10n.tr("shell.toolbar.hosts"))

            Spacer(minLength: 2)

            Button {
                shell.openHostsCenter(tab: .hosts)
            } label: {
                HStack(spacing: 5) {
                    Circle()
                        .fill(healthInfo.color)
                        .frame(width: 6, height: 6)
                    Text(compactFooter ? healthInfo.compactLabel : healthInfo.label)
                        .font(.system(size: 10.5, design: .monospaced))
                        .foregroundStyle(theme.secondaryText)
                        .lineLimit(1)
                        .monospacedDigit()
                        .contentTransition(.numericText())
                        .fixedSize(horizontal: true, vertical: false)
                }
                .padding(.horizontal, 8)
                .frame(height: 26)
                .background(ShellColors.chromeControl(scheme), in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(SidebarPressableButtonStyle())
            .help(ShellL10n.tr("sidebar.footer.status_help", healthInfo.label))
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { w in
            if w > 0 { footerWidth = w }
        }
    }
}

// MARK: - Project Grouped Mode (项目)

private struct ProjectGroupedList: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let query: String

    private struct ProjectGroup: Identifiable {
        let id: String
        let path: String
        let title: String
        let pinnedID: String?
        let tabs: [KoreTabRef]
    }

    private var groups: [ProjectGroup] {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        var byPath: [String: [KoreTabRef]] = [:]
        var pathOrder: [String] = []
        var pinnedByPath: [String: KorePinnedProject] = [:]

        for pin in model.pinnedProjects {
            pinnedByPath[pin.path] = pin
            if byPath[pin.path] == nil {
                byPath[pin.path] = []
                pathOrder.append(pin.path)
            }
        }

        for tab in model.tabOrder {
            let rep = model.representativeBlock(of: tab).flatMap(model.block)
            let rawPath = PaneTitle.cwd(rep) ?? "~"
            let path = model.normalizeProjectPath(rawPath)
            if byPath[path] == nil {
                byPath[path] = []
                pathOrder.append(path)
            }
            byPath[path, default: []].append(tab)
        }

        return pathOrder.compactMap { path in
            let pin = pinnedByPath[path]
            let title = pin?.displayName ?? (path == "~" ? "~" : ((path as NSString).lastPathComponent.isEmpty ? path : (path as NSString).lastPathComponent))
            let allTabs = byPath[path] ?? []
            let matchingTabs: [KoreTabRef]
            if q.isEmpty {
                matchingTabs = allTabs
            } else if path.lowercased().contains(q) || title.lowercased().contains(q) {
                matchingTabs = allTabs
            } else {
                matchingTabs = allTabs.filter { tab in
                    let tabTitle = model.window(tab).map { SidebarText.tabTitle($0, in: model) } ?? tab.windowID
                    return tabTitle.lowercased().contains(q)
                }
                if matchingTabs.isEmpty { return nil }
            }
            return ProjectGroup(id: path, path: path, title: title, pinnedID: pin?.id, tabs: matchingTabs)
        }
    }

    var body: some View {
        if groups.isEmpty {
            Text(ShellL10n.tr("sidebar.empty.projects"))
                .font(.system(size: 12))
                .foregroundStyle(theme.tertiaryText)
                .padding(.horizontal, 16)
                .padding(.top, 16)
        } else {
            ForEach(Array(groups.enumerated()), id: \.element.id) { index, group in
                let key = "project:\(group.path)"
                let collapsed = shell.collapsedSessions.contains(key)
                HStack(spacing: 5) {
                    Image(systemName: "folder")
                        .font(.system(size: 11))
                        .foregroundStyle(theme.secondaryText)
                    Text(group.title)
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(theme.secondaryText)
                        .lineLimit(1)
                    if group.tabs.count > 0 {
                        Text("\(group.tabs.count)")
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(theme.tertiaryText)
                    }
                    Spacer(minLength: 2)
                    Button {
                        shell.newTerminalDefaultCwd = group.path
                        shell.showNewTerminalPopover = true
                    } label: {
                        Image(systemName: "plus")
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(theme.secondaryText)
                            .frame(width: 20, height: 20)
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .help(ShellL10n.tr("sidebar.project.new_terminal_at", group.path))

                    Button {
                        shell.toggleCollapsed(key)
                    } label: {
                        Image(systemName: "chevron.down")
                            .font(.system(size: 9.5, weight: .semibold))
                            .foregroundStyle(theme.tertiaryText)
                            .rotationEffect(.degrees(collapsed ? -90 : 0))
                            .frame(width: 18, height: 18)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 12)
                .frame(height: 26)
                .padding(.top, index == 0 ? 4 : 6)
                .contentShape(Rectangle())
                .onTapGesture { shell.toggleCollapsed(key) }
                .contextMenu {
                    Button(ShellL10n.tr("sidebar.project.new_terminal_here")) {
                        shell.newTerminalDefaultCwd = group.path
                        shell.showNewTerminalPopover = true
                    }
                    if let pinID = group.pinnedID {
                        Button(ShellL10n.tr("sidebar.project.unpin"), role: .destructive) {
                            model.unpinProject(id: pinID)
                        }
                    }
                }

                if !collapsed {
                    if group.tabs.isEmpty {
                        Button {
                            shell.newTerminalDefaultCwd = group.path
                            shell.showNewTerminalPopover = true
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "plus.circle")
                                    .font(.system(size: 11))
                                Text(ShellL10n.tr("sidebar.project.launch_terminal", group.path))
                                    .font(.system(size: 11.5))
                                    .lineLimit(1)
                            }
                            .foregroundStyle(theme.tertiaryText)
                            .padding(.horizontal, 18)
                            .padding(.vertical, 5)
                        }
                        .buttonStyle(.plain)
                    } else {
                        ForEach(group.tabs, id: \.self) { tab in
                            TabRow(tab: tab)
                        }
                    }
                }
            }
        }
    }
}

/// Sidebar metrics (preserved for compatibility across Shell views).
enum SidebarMetrics {
    static let topRowHeight: CGFloat = 38
    static let footerHeight: CGFloat = 46
    static let topRowCenterY: CGFloat = 25
    static let hideSidebarFrame = CGRect(x: 92, y: 13, width: 30, height: 25)
    static let topRowTrailing: CGFloat = 231
    static let topButtonWidth: CGFloat = 30
    static let rowHeight: CGFloat = 30
    static let rowPitch: CGFloat = 32
    static let capsuleInset: CGFloat = 9
    static let capsuleHeight: CGFloat = 32
    static let capsuleRadius: CGFloat = 10
    static let activityRowHeight: CGFloat = 46
    static let headerHeight: CGFloat = 25
    static let firstHeaderTop: CGFloat = 6
    static let headerGap: CGFloat = 12
}

/// What the sidebar and the window title call a tab, a session and a host.
@MainActor
enum SidebarText {
    static func tabTitle(_ window: KoreWindowView, in model: WorkspaceModel) -> String {
        if !WorkspaceModel.isDefaultWindowLabel(window) { return window.label }
        guard let focused = window.focusedBlockID ?? window.blockIDs.first else { return window.label }
        return PaneTitle.headerTitle(model.block(focused), fallback: window.label)
    }

    static func windowTitle(_ model: WorkspaceModel) -> String {
        guard model.connected, let session = model.selectedSession, let window = model.selectedWindow else { return "Kore" }
        return "\(tabTitle(window, in: model)) - \(model.sessionLabel(session))"
    }

    static func showsHostHeaders(_ model: WorkspaceModel) -> Bool {
        KoreHostDirectory.showsHostHeaders(savedCount: model.hosts.count,
                                           activeIsSaved: model.activeHostID != nil,
                                           connected: model.connected)
    }
}

/// Preserved toggle button type for any callers.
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

/// Keys of Customize View > Tab Buttons.
enum SidebarTabButtons {
    static let navigationKey = "kore.sidebar.tabButtons.navigation"
    static let activityKey = "kore.sidebar.tabButtons.activity"
    static let paletteKey = "kore.sidebar.tabButtons.palette"
    static let newTabKey = "kore.sidebar.tabButtons.newTab"
}

struct ToolbarIconButton: View {
    @Environment(\.koreTheme) private var theme
    @Environment(\.isEnabled) private var isEnabled
    @State private var hovering = false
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
                .background(Capsule().fill(Color.primary.opacity(lit ? 0.07 : 0)).padding(2))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(lit ? Color.primary : theme.secondaryText)
        .frame(width: width, height: height)
        .onHover { hovering = $0 }
        .rexTooltip(tooltip ?? title)
        .accessibilityLabel(Text(title))
        .modifier(OptionalAccessibilityValue(value: value))
    }

    private var lit: Bool { hovering && isEnabled }
}

private struct OptionalAccessibilityValue: ViewModifier {
    let value: String?
    func body(content: Content) -> some View {
        if let value { content.accessibilityValue(Text(value)) } else { content }
    }
}

// MARK: - Session & Tab Rows

private struct SessionHeaderRow: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let session: String
    let first: Bool
    @State private var hovering = false
    @State private var isDropTargeted = false

    var body: some View {
        let collapsed = shell.collapsedSessions.contains(session)
        let label = model.sessionLabel(session)
        let help = collapsed ? ShellL10n.tr("sidebar.session.expand") : ShellL10n.tr("sidebar.session.collapse")
        HStack(spacing: 2) {
            Text(label)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(theme.secondaryText)
                .lineLimit(1)
                .padding(.leading, 6)
            Spacer(minLength: 0)
            ToolbarIconButton(symbol: "plus", title: ShellL10n.tr("workspace.empty.tabs.action"), width: 22, height: 18, symbolSize: 11) {
                Task { await model.newTab(in: session) }
            }
            .disabled(!model.connected)
            .opacity(hovering ? 1 : 0)
            ToolbarIconButton(symbol: "chevron.down", title: help, width: 22, height: 20, symbolSize: 10) {
                shell.toggleCollapsed(session)
            }
            .rotationEffect(.degrees(collapsed ? -90 : 0))
            .opacity(hovering || collapsed ? 1 : 0)
        }
        .frame(height: SidebarMetrics.headerHeight)
        .background(
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .fill(isDropTargeted ? Color.accentColor.opacity(0.16) : Color.clear)
        )
        .contentShape(Rectangle())
        .onTapGesture(count: 2) {
            model.select(session: session)
            WorkspaceActions.shared.perform("session.rename")
        }
        .onTapGesture { shell.toggleCollapsed(session) }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text(label))
        .accessibilityHint(Text(help))
        .padding(.leading, 8)
        .padding(.trailing, 10)
        .onHover { hovering = $0 }
        .padding(.top, first ? SidebarMetrics.firstHeaderTop : SidebarMetrics.headerGap)
        .padding(.bottom, 1)
        .contextMenu { SidebarMenus.SessionHeader(session: session) }
        .dropDestination(for: String.self) { items, _ in
            guard let payload = items.first, let source = KoreTabRef.fromTransferPayload(payload),
                  source.sessionID != session else { return false }
            model.moveTab(source, to: session)
            return true
        } isTargeted: { isDropTargeted = $0 }
    }
}

struct TabRow: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let tab: KoreTabRef
    var twoLine = false
    var activeTabNS: Namespace.ID? = nil
    @State private var hovering = false
    @State private var isDropTargeted = false

    var body: some View {
        let window = model.window(tab)
        let blockIDs = window?.blockIDs ?? []
        let frontBlockID: String? = {
            if let hovered = shell.hoveredPaneID, blockIDs.contains(hovered) {
                return hovered
            }
            if let sel = model.selectedBlock, blockIDs.contains(sel) {
                return sel
            }
            return window?.focusedBlockID ?? blockIDs.first
        }()
        let focused = frontBlockID.flatMap(model.block)
        let selected = shell.mainView == .workspace && model.selectedTab == tab
        let title = window.map { SidebarText.tabTitle($0, in: model) } ?? tab.windowID
        let state = ActivityState(window: window, in: model)
        let progress = model.tabProgress(for: tab)
        let exitCode = model.tabExitCode(for: tab)
        let isUnread = model.tabHasUnread(tab)
        let isMuted = model.mutedTabs.contains(tab)
        VStack(spacing: 0) {
            HStack(spacing: 7) {
                ZStack(alignment: .topTrailing) {
                    StackedPaneIconsView(
                        blockIDs: blockIDs,
                        frontBlockID: frontBlockID,
                        fallbackStateColor: stateDotColor(state)
                    )
                    if isUnread {
                        Circle()
                            .fill(Color.accentColor)
                            .frame(width: 6, height: 6)
                            .offset(x: 2, y: -1)
                    }
                }
                VStack(alignment: .leading, spacing: 1.5) {
                    if twoLine {
                        Text(title)
                            .font(.system(size: 12.5, weight: (isUnread || selected) ? .semibold : .regular))
                            .foregroundStyle(theme.primaryText)
                            .lineLimit(1)
                            .truncationMode(.tail)
                        let cwd = PaneTitle.cwd(focused) ?? ""
                        let sub = [model.sessionLabel(tab.sessionID), state?.localizedTitle ?? "", cwd]
                            .filter { !$0.isEmpty }
                            .joined(separator: " · ")
                        Text(sub)
                            .font(.system(size: 10.5))
                            .foregroundStyle(theme.secondaryText)
                            .lineLimit(1)
                    } else if let window, WorkspaceModel.isDefaultWindowLabel(window) {
                        let parts = PaneTitle.splitTitleAndCwd(focused, fallback: window.label)
                        HStack(spacing: 4) {
                            Text(parts.primary)
                                .font(.system(size: 12.5, weight: (isUnread || selected) ? .semibold : .regular))
                                .foregroundStyle(theme.primaryText)
                                .lineLimit(1)
                                .layoutPriority(1)
                            if let cwd = parts.secondary {
                                Text(cwd)
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(theme.tertiaryText)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                                    .layoutPriority(0)
                            }
                        }
                    } else {
                        Text(title)
                            .font(.system(size: 12.5, weight: (isUnread || selected) ? .semibold : .regular))
                            .foregroundStyle(theme.primaryText)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                }
                Spacer(minLength: 2)
                if hovering {
                    ToolbarIconButton(symbol: "xmark", title: ShellL10n.tr("sidebar.tab.close"),
                                      tooltip: ShellL10n.tr("sidebar.tab.close"), width: 16, height: 16, symbolSize: 9) {
                        Task { await model.closeTab(tab) }
                    }
                } else {
                    HStack(spacing: 4) {
                        if isMuted {
                            Image(systemName: "bell.slash")
                                .font(.system(size: 10))
                                .foregroundStyle(theme.tertiaryText)
                        }
                        if let progress {
                            TabProgressIndicator(progress: progress)
                        } else if let exitCode, exitCode != 0 {
                            TabExitCodePill(code: exitCode)
                        } else if let state, state != .idle {
                            ActivityBadge(state: state)
                        } else if let exitCode, exitCode == 0 {
                            TabExitCodePill(code: 0)
                        }
                    }
                }
            }
            if let progress, progress.state == .set || progress.state == .pause || progress.state == .error,
               progress.progress >= 0 {
                TabProgressBar(progress: progress)
                    .padding(.horizontal, 8)
                    .padding(.bottom, 2)
            }
        }
        .padding(.leading, 9)
        .padding(.trailing, 7)
        .frame(height: twoLine ? SidebarMetrics.activityRowHeight : SidebarMetrics.rowHeight)
        .background {
            RowCapsule(selected: selected, hovering: hovering, cardStyle: twoLine, activeTabNS: activeTabNS)
                .padding(.vertical, -1)
        }
        .overlay(
            RoundedRectangle(cornerRadius: SidebarMetrics.capsuleRadius, style: .continuous)
                .strokeBorder(isDropTargeted ? Color.accentColor : Color.clear, lineWidth: 1.5)
        )
        .contentShape(Rectangle())
        .onTapGesture(count: 2) {
            withAnimation(reduceMotion ? nil : .spring(response: 0.24, dampingFraction: 0.85)) {
                model.select(tab: tab)
            }
            WorkspaceActions.shared.perform("client.tab.rename")
        }
        .onTapGesture {
            withAnimation(reduceMotion ? nil : .spring(response: 0.24, dampingFraction: 0.85)) {
                model.select(tab: tab)
                shell.mainView = .workspace
            }
        }
        .rexPreview(title)
        .onHover { inside in
            withAnimation(.easeOut(duration: 0.10)) {
                hovering = inside
            }
        }
        .draggable(tab.transferPayload)
        .dropDestination(for: String.self) { items, _ in
            guard let payload = items.first, let source = KoreTabRef.fromTransferPayload(payload),
                  source != tab else { return false }
            model.dropTab(source, onto: tab)
            return true
        } isTargeted: { isDropTargeted = $0 }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(Text(title))
        .accessibilityValue(Text(state?.localizedTitle ?? ""))
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
        .padding(.horizontal, SidebarMetrics.capsuleInset)
        .padding(.bottom, twoLine ? 4 : (SidebarMetrics.rowPitch - SidebarMetrics.rowHeight))
        .contextMenu { SidebarMenus.TabRow(tab: tab) }
    }

    private func stateDotColor(_ state: ActivityState?) -> Color? {
        switch state {
        case .blocked: return .orange
        case .error: return .red
        case .working: return ShellColors.workingAccent
        case .done: return .green
        default: return nil
        }
    }
}

/// Signature Rex stacked overlapping multi-pane icons:
/// When a workspace tab has >=2 split panes (e.g. Claude Code + zsh), both icons render
/// diagonally overlapped; hovering or focusing either pane smoothly springs its icon to the front!
private struct StackedPaneIconsView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let blockIDs: [String]
    let frontBlockID: String?
    let fallbackStateColor: Color?

    private var orderedIDs: [String] {
        guard !blockIDs.isEmpty else { return [] }
        let front = frontBlockID.flatMap { blockIDs.contains($0) ? $0 : nil } ?? blockIDs[0]
        let others = blockIDs.filter { $0 != front }
        if let secondary = others.first {
            return [secondary, front]
        }
        return [front]
    }

    var body: some View {
        let items = orderedIDs
        if items.count <= 1 {
            let block = items.first.flatMap(model.block)
            let brand = KoreAgentBrand(block: block)
            KoreAgentBrandIcon(
                brand: brand,
                size: 15,
                monochromeColor: brand == .shell ? (fallbackStateColor ?? theme.secondaryText) : nil
            )
            .frame(width: 18, height: 18)
        } else {
            let backID = items[0]
            let frontID = items[1]
            let backBlock = model.block(backID)
            let frontBlock = model.block(frontID)
            let backBrand = KoreAgentBrand(block: backBlock)
            let frontBrand = KoreAgentBrand(block: frontBlock)
            let haloColor = scheme == .dark ? Color(koreHex: 0x1A1B20) : Color(koreHex: 0xF2F2F5)

            ZStack(alignment: .leading) {
                KoreAgentBrandIcon(
                    brand: backBrand,
                    size: 13.5,
                    monochromeColor: backBrand == .shell ? theme.secondaryText : nil
                )
                .frame(width: 14, height: 14)
                .scaleEffect(0.88)
                .opacity(0.86)
                .offset(x: 7, y: 0.5)
                .zIndex(0)
                .id("stack-icon-\(backID)")

                KoreAgentBrandIcon(
                    brand: frontBrand,
                    size: 15,
                    monochromeColor: frontBrand == .shell ? (fallbackStateColor ?? theme.primaryText) : nil
                )
                .frame(width: 16, height: 16)
                .background(
                    RoundedRectangle(cornerRadius: 4.5, style: .continuous)
                        .fill(haloColor)
                        .padding(-1.2)
                )
                .shadow(color: .black.opacity(scheme == .dark ? 0.35 : 0.14), radius: 2, y: 0.8)
                .offset(x: 0, y: 0)
                .zIndex(1)
                .id("stack-icon-\(frontID)")
            }
            .frame(width: 22, height: 18, alignment: .leading)
            .animation(reduceMotion ? nil : .spring(response: 0.25, dampingFraction: 0.80), value: frontID)
        }
    }
}

/// Quiet Rex-style top bar icon button with instant hover + press tactile feedback.
private struct SidebarTopIconButton: View {
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme

    let symbol: String
    let active: Bool
    var badgeDot: Color? = nil
    let tooltip: String
    var shortcut: String? = nil
    var disabled: Bool = false
    let action: () -> Void

    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            ZStack(alignment: .topTrailing) {
                Image(systemName: symbol)
                    .font(.system(size: 13, weight: active ? .semibold : .medium))
                    .foregroundStyle(
                        disabled ? theme.tertiaryText.opacity(0.45)
                            : (active ? Color.accentColor : (hovering ? theme.primaryText : theme.secondaryText))
                    )
                    .frame(width: 28, height: 26)
                    .background(
                        RoundedRectangle(cornerRadius: 7, style: .continuous)
                            .fill(
                                active ? Color.accentColor.opacity(scheme == .dark ? 0.18 : 0.12)
                                    : (hovering && !disabled ? ShellColors.chromeHover(scheme) : Color.clear)
                            )
                    )
                    .contentShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
                if let badgeDot {
                    Circle()
                        .fill(badgeDot)
                        .frame(width: 5.5, height: 5.5)
                        .offset(x: -4, y: 4)
                }
            }
        }
        .buttonStyle(SidebarPressableButtonStyle())
        .disabled(disabled)
        .onHover { hovering = $0 }
        .animation(.easeOut(duration: 0.11), value: hovering)
        .paneTooltip(tooltip, shortcut: shortcut)
        .accessibilityLabel(Text(tooltip))
    }
}

/// Compact secondary sidebar tool icon button (Files, Browser, Pin).
private struct SidebarCompactToolButton: View {
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme

    let symbol: String
    let active: Bool
    let help: String
    var disabled: Bool = false
    let action: () -> Void

    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 11.5, weight: active ? .semibold : .medium))
                .foregroundStyle(
                    disabled ? theme.tertiaryText.opacity(0.45)
                        : (active ? Color.accentColor : (hovering ? theme.primaryText : theme.secondaryText))
                )
                .frame(width: 24, height: 24)
                .background(
                    Circle().fill(
                        active ? Color.accentColor.opacity(scheme == .dark ? 0.18 : 0.12)
                            : (hovering && !disabled ? ShellColors.chromeHover(scheme) : Color.clear)
                    )
                )
                .contentShape(Circle())
        }
        .buttonStyle(SidebarPressableButtonStyle())
        .disabled(disabled)
        .onHover { hovering = $0 }
        .animation(.easeOut(duration: 0.10), value: hovering)
        .help(help)
    }
}

/// Level-1 Host Node header inside the unified `Host Node -> Session -> Tab -> Panel` sidebar tree.
private struct HostNodeHeaderRow: View {
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme

    let nodeKey: String
    let label: String
    let sessionCount: Int?
    let online: Bool
    let isActive: Bool
    let collapsed: Bool
    let onToggle: () -> Void
    let onNewSession: (() -> Void)?

    @State private var hovering = false

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "chevron.right")
                .font(.system(size: 9, weight: .semibold))
                .foregroundStyle(theme.tertiaryText)
                .rotationEffect(.degrees(collapsed ? 0 : 90))
                .frame(width: 10)
            Circle()
                .fill(online ? Color.green : Color.secondary.opacity(0.45))
                .frame(width: 6.5, height: 6.5)
            Text(label)
                .font(.system(size: 11.5, weight: isActive ? .semibold : .medium))
                .foregroundStyle(isActive ? theme.primaryText : theme.secondaryText)
                .lineLimit(1)
                .truncationMode(.tail)
            if let sessionCount {
                Text("\(sessionCount)")
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(theme.tertiaryText)
                    .monospacedDigit()
                    .contentTransition(.numericText(value: Double(sessionCount)))
            }
            Spacer(minLength: 4)
            if let onNewSession, hovering {
                ToolbarIconButton(
                    symbol: "plus",
                    title: ShellL10n.tr("hierarchy.node.new_session"),
                    tooltip: ShellL10n.tr("hierarchy.node.new_session"),
                    width: 18,
                    height: 18,
                    symbolSize: 10,
                    action: onNewSession
                )
            } else if !isActive {
                Image(systemName: "arrow.right.circle")
                    .font(.system(size: 11))
                    .foregroundStyle(hovering ? Color.accentColor : theme.tertiaryText.opacity(0.7))
            }
        }
        .padding(.horizontal, 8)
        .frame(height: 26)
        .background(
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .fill(hovering ? ShellColors.chromeHover(scheme) : Color.clear)
        )
        .contentShape(Rectangle())
        .onTapGesture(perform: onToggle)
        .onHover { hovering = $0 }
        .animation(.easeOut(duration: 0.12), value: hovering)
        .animation(.spring(response: 0.22, dampingFraction: 0.85), value: collapsed)
        .padding(.horizontal, 6)
        .padding(.top, 2)
        .help(isActive ? label : ShellL10n.tr("hierarchy.node.switch"))
    }
}

/// Instant tactile scale feedback on press for sidebar chrome controls.
private struct SidebarPressableButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? 0.94 : 1.0)
            .opacity(configuration.isPressed ? 0.82 : 1.0)
            .animation(.spring(response: 0.18, dampingFraction: 0.78), value: configuration.isPressed)
    }
}

private extension KoreTabRef {
    var transferPayload: String { "kore-tab:\(sessionID):::\(windowID)" }

    static func fromTransferPayload(_ raw: String) -> KoreTabRef? {
        guard raw.hasPrefix("kore-tab:") else { return nil }
        let body = raw.dropFirst("kore-tab:".count)
        guard let range = body.range(of: ":::") else { return nil }
        let sid = String(body[..<range.lowerBound])
        let wid = String(body[range.upperBound...])
        guard !sid.isEmpty, !wid.isEmpty else { return nil }
        return KoreTabRef(sessionID: sid, windowID: wid)
    }
}

private struct TabProgressIndicator: View {
    let progress: KoreTerminalProgressState

    var body: some View {
        switch progress.state {
        case .indeterminate:
            ProgressView().controlSize(.mini).help(ShellL10n.tr("sidebar.tab.progress.running"))
        case .set, .pause, .error:
            let fraction = min(max(Double(progress.progress) / 100.0, 0), 1)
            let tint: Color = progress.state == .error ? .red : (progress.state == .pause ? .orange : .accentColor)
            ZStack {
                Circle().stroke(tint.opacity(0.22), lineWidth: 2)
                Circle()
                    .trim(from: 0, to: fraction)
                    .stroke(tint, style: StrokeStyle(lineWidth: 2, lineCap: .round))
                    .rotationEffect(.degrees(-90))
            }
            .frame(width: 12, height: 12)
            .help(ShellL10n.tr("sidebar.tab.progress.percent", max(0, progress.progress)))
        default:
            EmptyView()
        }
    }
}

private struct TabProgressBar: View {
    let progress: KoreTerminalProgressState

    var body: some View {
        let fraction = min(max(Double(progress.progress) / 100.0, 0), 1)
        let tint: Color = progress.state == .error ? .red : (progress.state == .pause ? .orange : .accentColor)
        GeometryReader { proxy in
            ZStack(alignment: .leading) {
                Capsule().fill(tint.opacity(0.18))
                Capsule().fill(tint).frame(width: proxy.size.width * fraction)
            }
        }
        .frame(height: 2)
    }
}

private struct TabExitCodePill: View {
    let code: Int32

    var body: some View {
        if code == 0 {
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: 10))
                .foregroundStyle(.green.opacity(0.8))
                .help(ShellL10n.tr("sidebar.tab.exit_ok"))
        } else {
            Text("\(code)")
                .font(.system(size: 9, weight: .semibold, design: .monospaced))
                .padding(.horizontal, 5)
                .padding(.vertical, 1)
                .background(Color.red.opacity(0.18), in: Capsule())
                .foregroundStyle(.red)
                .help(ShellL10n.tr("sidebar.tab.exit_code", code))
        }
    }
}

private struct RowCapsule: View {
    @Environment(\.colorScheme) private var scheme
    let selected: Bool
    let hovering: Bool
    var cardStyle: Bool = false
    var activeTabNS: Namespace.ID? = nil

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: SidebarMetrics.capsuleRadius, style: .continuous)
        if selected {
            if let ns = activeTabNS {
                shape
                    .fill(ShellColors.selectedRow(scheme))
                    .overlay(shape.strokeBorder(ShellColors.selectedRowBorder(scheme), lineWidth: 0.5))
                    .matchedGeometryEffect(id: "sidebar-active-tab", in: ns)
            } else {
                shape
                    .fill(ShellColors.selectedRow(scheme))
                    .overlay(shape.strokeBorder(ShellColors.selectedRowBorder(scheme), lineWidth: 0.5))
            }
        } else if cardStyle {
            shape.fill(hovering ? ShellColors.chromeHover(scheme) : ShellColors.chromeControl(scheme))
        } else if hovering {
            shape.fill(ShellColors.chromeHover(scheme))
        }
    }
}

/// Activity priority order: Blocked, Error, Working, Done, Idle.
enum ActivityState: Int, Comparable, CaseIterable {
    case blocked, error, working, done, idle

    @MainActor init?(window: KoreWindowView?, in model: WorkspaceModel) {
        guard let window else { return nil }
        guard let state = window.blockIDs.compactMap({ ActivityState(block: model.block($0)) }).min() else { return nil }
        self = state
    }

    init?(block: KorePaneInfo?) {
        switch block?.activity?.lowercased() {
        case "blocked", "waiting", "needs_input": self = .blocked
        case "error", "failed": self = .error
        case "working", "running", "busy", "thinking": self = .working
        case "done", "finished", "complete": self = .done
        case "idle": self = .idle
        default: return nil
        }
    }

    static func < (a: Self, b: Self) -> Bool { a.rawValue < b.rawValue }

    var title: String {
        switch self {
        case .blocked: return "Blocked"
        case .error: return "Error"
        case .working: return "Working"
        case .done: return "Done"
        case .idle: return "Idle"
        }
    }

    @MainActor var localizedTitle: String {
        switch self {
        case .blocked: return ShellL10n.tr("activity.blocked")
        case .error: return ShellL10n.tr("activity.error")
        case .working: return ShellL10n.tr("activity.working")
        case .done: return ShellL10n.tr("activity.done")
        case .idle: return ShellL10n.tr("activity.idle")
        }
    }
}

struct ActivityBadge: View {
    let state: ActivityState
    var body: some View {
        switch state {
        case .working:
            ProgressView().controlSize(.mini).help(ShellL10n.tr("activity.working"))
        case .done:
            Circle().fill(Color.green).frame(width: 7, height: 7).help(ShellL10n.tr("activity.done"))
        default:
            Text(state.localizedTitle)
                .font(.system(size: 10, weight: .semibold))
                .padding(.horizontal, 6).padding(.vertical, 1)
                .background(state == .blocked ? Color.orange.opacity(0.2) : Color.red.opacity(0.18), in: Capsule())
                .foregroundStyle(state == .blocked ? Color.orange : Color.red)
        }
    }
}

/// Activity mode list grouped into Needs Attention → Working → Done → Idle.
private struct ActivityList: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let query: String
    var activeTabNS: Namespace.ID? = nil

    private enum Bucket: String, CaseIterable {
        case attention
        case working
        case done
        case idle

        @MainActor var localizedTitle: String {
            switch self {
            case .attention: return ShellL10n.tr("activity.bucket.attention")
            case .working: return ShellL10n.tr("activity.working")
            case .done: return ShellL10n.tr("activity.done")
            case .idle: return ShellL10n.tr("activity.idle")
            }
        }

        var tint: Color {
            switch self {
            case .attention: return .orange
            case .working: return ShellColors.workingAccent
            case .done: return .green
            case .idle: return .secondary
            }
        }
    }

    private func bucket(for state: ActivityState) -> Bucket {
        switch state {
        case .blocked, .error: return .attention
        case .working: return .working
        case .done: return .done
        case .idle: return .idle
        }
    }

    var body: some View {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let items: [(KoreTabRef, Bucket)] = model.tabOrder.compactMap { tab in
            let win = model.window(tab)
            if !q.isEmpty {
                let title = win.map { SidebarText.tabTitle($0, in: model) } ?? tab.windowID
                let sess = model.sessionLabel(tab.sessionID)
                guard title.lowercased().contains(q) || sess.lowercased().contains(q) else { return nil }
            }
            let st = ActivityState(window: win, in: model) ?? .idle
            return (tab, bucket(for: st))
        }
        let populated = Bucket.allCases.filter { b in items.contains { $0.1 == b } }
        if items.isEmpty {
            Text(q.isEmpty ? ShellL10n.tr("sidebar.empty.activity") : ShellL10n.tr("sidebar.empty.activity_matches"))
                .font(.system(size: 12)).foregroundStyle(theme.tertiaryText)
                .padding(.leading, 18).padding(.top, 14)
        }
        ForEach(Array(populated.enumerated()), id: \.element) { index, b in
            let key = "activity:\(b.rawValue)"
            let rows = items.filter { $0.1 == b }.map(\.0)
            ActivityGroupHeader(title: b.localizedTitle, count: rows.count, tint: b.tint, key: key, first: index == 0)
            if !shell.collapsedSessions.contains(key) {
                ForEach(rows, id: \.self) { tab in
                    TabRow(tab: tab, twoLine: true, activeTabNS: activeTabNS)
                }
            }
        }
    }
}

private struct ActivityGroupHeader: View {
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let title: String
    let count: Int
    let tint: Color
    let key: String
    let first: Bool
    @State private var hovering = false

    var body: some View {
        let collapsed = shell.collapsedSessions.contains(key)
        let help = collapsed ? ShellL10n.tr("sidebar.group.expand") : ShellL10n.tr("sidebar.group.collapse")
        HStack(spacing: 6) {
            Circle()
                .fill(tint)
                .frame(width: 6, height: 6)
                .padding(.leading, 6)
            Text(title)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(theme.secondaryText)
            Text("\(count)")
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(theme.tertiaryText)
                .monospacedDigit()
                .contentTransition(.numericText(value: Double(count)))
            Spacer(minLength: 0)
            ToolbarIconButton(symbol: "chevron.down", title: help, width: 22, height: 20, symbolSize: 10) {
                shell.toggleCollapsed(key)
            }
            .rotationEffect(.degrees(collapsed ? -90 : 0))
            .opacity(hovering || collapsed ? 1 : 0)
        }
        .frame(height: SidebarMetrics.headerHeight)
        .contentShape(Rectangle())
        .onTapGesture { shell.toggleCollapsed(key) }
        .padding(.leading, 8)
        .padding(.trailing, 10)
        .onHover { hovering = $0 }
        .padding(.top, first ? SidebarMetrics.firstHeaderTop : SidebarMetrics.headerGap)
        .padding(.bottom, 2)
    }
}
#endif
