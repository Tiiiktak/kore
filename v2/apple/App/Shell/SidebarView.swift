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

    @State private var showServerMenu = false
    @State private var showPinProjectPopover = false
    @State private var pinProjectPath = "~"
    @Namespace private var modeNS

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
            // Unobstructed top traffic-lights titlebar drag band: nothing ever collides with window buttons!
            WindowDragArea()
                .frame(height: ShellMetrics.titlebarRowHeight)

            // 1. Header Row: ServerProfileMenu capsule + Collapse Sidebar button
            headerRow
                .padding(.horizontal, 10)
                .padding(.bottom, 8)

            // 2. Search + Quick Launch Row
            searchAndLaunchRow
                .padding(.horizontal, 10)
                .padding(.bottom, 7)

            // 3. Overview (总览) Full-Width Liquid Glass Pill
            overviewRow
                .padding(.horizontal, 10)
                .padding(.bottom, 7)

            // 4. Filter & Grouping Bar (工作区 | 活动 | 项目 + Host filter + Pin Project)
            filterControlsRow
                .padding(.horizontal, 10)
                .padding(.bottom, 6)

            // 5. Main Scrollable List
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 2) {
                    if !model.connected {
                        disconnectedPrompt
                    } else {
                        switch shell.sidebarMode {
                        case .workspace:
                            workspaceTreeList
                        case .activity:
                            ActivityList(query: shell.filterText)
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
            .accessibilityLabel(Text("工作区与项目列表"))

            // 6. Bottom Footer Bar: 设置 + 主机 + Live Health Capsule
            WebStyleSidebarFooter()
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
        }
        .frame(maxHeight: .infinity)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text("Sidebar Tabs"))
    }

    // MARK: - 1. Header Row (ServerProfileMenu + Collapse)

    private var headerRow: some View {
        KoreGlassContainer(spacing: 6) {
            HStack(spacing: 6) {
                Button {
                    showServerMenu.toggle()
                } label: {
                    HStack(spacing: 6) {
                        KoreLogoMark(size: 16)
                        Text("kore")
                            .font(.system(size: 13.5, weight: .semibold, design: .monospaced))
                            .foregroundStyle(theme.primaryText)
                        if let activeName = activeHostLabel {
                            Text(activeName)
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(theme.secondaryText)
                                .lineLimit(1)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(Color.primary.opacity(scheme == .dark ? 0.10 : 0.06), in: Capsule())
                        }
                        Image(systemName: "chevron.down")
                            .font(.system(size: 9.5, weight: .semibold))
                            .foregroundStyle(theme.secondaryText)
                    }
                    .padding(.horizontal, 9)
                    .frame(height: 30)
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Capsule())
                .popover(isPresented: $showServerMenu, arrowEdge: .bottom) {
                    ServerProfileMenuPopover(isPresented: $showServerMenu)
                        .environmentObject(model)
                        .environmentObject(shell)
                }
                .help("切换服务器配置")

                Spacer(minLength: 4)

                Button {
                    WorkspaceActions.shared.perform("client.sidebar.toggle")
                } label: {
                    Image(systemName: "sidebar.leading")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                        .frame(width: 28, height: 28)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Circle())
                .help("收起工作区栏 (⌘B)")
                .accessibilityLabel(Text("Hide Sidebar"))
            }
        }
    }

    private var activeHostLabel: String? {
        if let active = model.activeHost?.label, !active.isEmpty { return active }
        if let host = model.host {
            return host.label.isEmpty ? host.hostname : host.label
        }
        return nil
    }

    // MARK: - 2. Search + Quick Launch Row

    private var searchAndLaunchRow: some View {
        KoreGlassContainer(spacing: 6) {
            HStack(spacing: 6) {
                HStack(spacing: 6) {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 11.5))
                        .foregroundStyle(theme.tertiaryText)
                    TextField("搜索项目或工作区…", text: $shell.filterText)
                        .textFieldStyle(.plain)
                        .font(.system(size: 12))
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
                        .accessibilityLabel(Text("Clear Filter"))
                    } else {
                        Button {
                            WorkspaceActions.shared.perform("client.palette.toggle")
                        } label: {
                            Text("⌘K")
                                .font(.system(size: 10, weight: .medium, design: .monospaced))
                                .foregroundStyle(theme.secondaryText)
                                .padding(.horizontal, 6)
                                .frame(height: 18)
                                .background(Color.primary.opacity(scheme == .dark ? 0.11 : 0.07), in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .help("命令面板 (⌘K)")
                    }
                }
                .padding(.horizontal, 10)
                .frame(height: 30)
                .koreGlassSurface(.regular, in: Capsule())

                Button {
                    shell.newTerminalDefaultCwd = nil
                    shell.showNewTerminalPopover.toggle()
                } label: {
                    Image(systemName: "plus")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(theme.primaryText)
                        .frame(width: 30, height: 30)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Circle())
                .disabled(!model.connected)
                .help("新建终端 / 启动 Agent")
                .accessibilityLabel(Text("New Terminal"))
                .popover(isPresented: $shell.showNewTerminalPopover, arrowEdge: .trailing) {
                    NewTerminalPopoverView(defaultCwd: shell.newTerminalDefaultCwd) {
                        shell.showNewTerminalPopover = false
                    }
                    .environmentObject(model)
                    .environmentObject(shell)
                }
            }
        }
    }

    // MARK: - 3. Overview (总览) Pill Row

    private var overviewRow: some View {
        let isOverview = shell.mainView == .overview
        return Button {
            withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                shell.mainView = isOverview ? .workspace : .overview
            }
        } label: {
            HStack(spacing: 8) {
                Image(systemName: "square.grid.2x2")
                    .font(.system(size: 12.5, weight: isOverview ? .semibold : .medium))
                    .foregroundStyle(isOverview ? Color.accentColor : theme.secondaryText)
                Text("总览")
                    .font(.system(size: 12.5, weight: isOverview ? .semibold : .medium))
                    .foregroundStyle(isOverview ? theme.primaryText : theme.secondaryText)
                Spacer(minLength: 4)
                HStack(spacing: 6) {
                    if needsYou || doneSomewhere {
                        Circle()
                            .fill(needsYou ? Color.orange : Color.green)
                            .frame(width: 6, height: 6)
                    }
                    Text("\(model.tabOrder.count)")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(theme.tertiaryText)
                        .monospacedDigit()
                }
            }
            .padding(.horizontal, 10)
            .frame(height: 31)
            .frame(maxWidth: .infinity)
            .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .buttonStyle(.plain)
        .koreGlassSurface(
            isOverview ? .tinted(Color.accentColor.opacity(0.20), interactive: true) : .interactive(clear: true),
            in: RoundedRectangle(cornerRadius: 10, style: .continuous)
        )
    }

    // MARK: - 4. Filter & Grouping Bar

    private var filterControlsRow: some View {
        HStack(spacing: 5) {
            KoreGlassContainer(spacing: 2) {
                HStack(spacing: 2) {
                    modeSegment(.workspace, title: "工作区", badge: false)
                    modeSegment(.activity, title: "活动", badge: activityAttentionCount > 0)
                    modeSegment(.project, title: "项目", badge: false)
                }
                .padding(2)
                .background(
                    Color.primary.opacity(scheme == .dark ? 0.07 : 0.05),
                    in: Capsule()
                )
            }

            Spacer(minLength: 2)

            if model.hosts.count > 1 {
                Menu {
                    Button {
                        shell.selectedHostFilter = nil
                    } label: {
                        HStack {
                            Text("全部机器 (\(model.tabOrder.count))")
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
                            Color.primary.opacity(shell.selectedHostFilter != nil ? 0.10 : 0.05),
                            in: Circle()
                        )
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .help("按机器筛选")
            }

            Button {
                pinProjectPath = "~"
                showPinProjectPopover.toggle()
            } label: {
                Image(systemName: "folder.badge.plus")
                    .font(.system(size: 11.5))
                    .foregroundStyle(theme.secondaryText)
                    .frame(width: 24, height: 24)
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .help("置顶项目目录")
            .popover(isPresented: $showPinProjectPopover, arrowEdge: .bottom) {
                VStack(alignment: .leading, spacing: 8) {
                    Text("置顶项目目录")
                        .font(.system(size: 12, weight: .semibold))
                    HStack(spacing: 6) {
                        TextField("/path/to/project", text: $pinProjectPath)
                            .textFieldStyle(.plain)
                            .font(.system(size: 12, design: .monospaced))
                            .padding(.horizontal, 8)
                            .frame(height: 28)
                            .background(Color.primary.opacity(0.06), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                            .onSubmit { submitPinProject() }
                        Button("添加") { submitPinProject() }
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
        return Button {
            withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                shell.sidebarMode = mode
            }
        } label: {
            HStack(spacing: 4) {
                Text(title)
                    .font(.system(size: 11, weight: active ? .semibold : .medium))
                if badge {
                    Circle()
                        .fill(Color.orange)
                        .frame(width: 5, height: 5)
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 22)
            .foregroundStyle(active ? theme.primaryText : theme.secondaryText)
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .koreGlassSurface(
            active ? .regular : .identity,
            in: Capsule()
        )
        .koreGlassID("sidebar-mode-\(mode.rawValue)", in: modeNS)
    }

    private func submitPinProject() {
        let trimmed = pinProjectPath.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        model.pinProject(hostID: model.activeHostID ?? model.host?.hostID ?? "local", path: trimmed)
        shell.sidebarMode = .project
        showPinProjectPopover = false
    }

    // MARK: - 5. Workspace Tree List

    @ViewBuilder
    private var workspaceTreeList: some View {
        let sessions = visibleSessions
        ForEach(Array(sessions.enumerated()), id: \.element) { index, session in
            SessionHeaderRow(session: session, first: index == 0)
            if !shell.collapsedSessions.contains(session) {
                ForEach(visibleTabs(in: session), id: \.self) { tab in
                    TabRow(tab: tab)
                }
            }
        }
        if sessions.isEmpty {
            VStack(spacing: 8) {
                Text(shell.filterText.isEmpty ? "暂无会话" : "没有匹配的工作区")
                    .font(.system(size: 12))
                    .foregroundStyle(theme.tertiaryText)
                if shell.filterText.isEmpty {
                    Button("新建终端") {
                        shell.newTerminalDefaultCwd = nil
                        shell.showNewTerminalPopover = true
                    }
                    .koreGlassButton()
                    .controlSize(.small)
                }
            }
            .frame(maxWidth: .infinity)
            .padding(.top, 24)
        }
    }

    private var disconnectedPrompt: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("未连接到服务器")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(theme.secondaryText)
            Text("在右侧连接或使用 kore://pair 快速配对主机。")
                .font(.system(size: 11))
                .foregroundStyle(theme.tertiaryText)
            Button("添加 / 配对主机…") { shell.showHostsManagerSheet = true }
                .koreGlassButton()
                .controlSize(.small)
        }
        .padding(.horizontal, 14)
        .padding(.top, 14)
    }

    private var visibleSessions: [String] {
        model.sessions.filter { !visibleTabs(in: $0).isEmpty || shell.filterText.isEmpty }
    }

    private func visibleTabs(in session: String) -> [KoreTabRef] {
        let query = shell.filterText.trimmingCharacters(in: .whitespaces)
        let windows = model.windows(in: session)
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
                Text(adding ? "连接新服务器" : "服务器配置")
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
                            Text("暂无已保存服务器")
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
                                                .foregroundStyle(Color(red: 215/255, green: 119/255, blue: 87/255))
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
                            Text("连接其他服务器…")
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
                            Text("配对与主机管理…")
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
                    TextField("名称（可选，如 GPU 集群）", text: $name)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 12))
                    TextField("https://host:port 或 kore://pair?...", text: $url)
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
                        Text(connecting ? "连接中…" : "连接并保存")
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

    private var healthInfo: (color: Color, label: String) {
        if !model.connected {
            return (.red, "未连接")
        }
        switch model.terminalState {
        case .open:
            if let rtt = model.terminalRTTms {
                return (.green, "已连接 · \(rtt)ms")
            }
            return (.green, "已连接")
        case .connecting, .reconnecting:
            return (.orange, "重连中…")
        case .failed:
            return (.red, "流已断开")
        case .idle:
            return (.green, "已连接")
        }
    }

    var body: some View {
        KoreGlassContainer(spacing: 6) {
            HStack(spacing: 6) {
                Button {
                    WorkspaceActions.shared.perform("client.settings")
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "gearshape")
                            .font(.system(size: 12.5))
                        Text("设置")
                            .font(.system(size: 12, weight: .medium))
                    }
                    .foregroundStyle(theme.secondaryText)
                    .padding(.horizontal, 9)
                    .frame(height: 28)
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Capsule())
                .help("设置 (⌘,)")

                Button {
                    shell.showHostsManagerSheet = true
                } label: {
                    Image(systemName: "server.rack")
                        .font(.system(size: 12.5))
                        .foregroundStyle(theme.secondaryText)
                        .frame(width: 28, height: 28)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Circle())
                .help("主机与配对管理")

                Spacer(minLength: 2)

                Button {
                    KoreSettingsWindowController.shared.show(tab: .remoteHosts)
                } label: {
                    HStack(spacing: 5) {
                        Circle()
                            .fill(healthInfo.color)
                            .frame(width: 6, height: 6)
                        Text(healthInfo.label)
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(theme.secondaryText)
                            .lineLimit(1)
                            .monospacedDigit()
                    }
                    .padding(.horizontal, 9)
                    .frame(height: 26)
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Capsule())
                .help("连接状态与诊断")
            }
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
            Text("暂无项目目录")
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
                    .help("在 \(group.path) 新建终端")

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
                    Button("在此目录新建终端") {
                        shell.newTerminalDefaultCwd = group.path
                        shell.showNewTerminalPopover = true
                    }
                    if let pinID = group.pinnedID {
                        Button("取消置顶", role: .destructive) {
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
                                Text("启动终端 (\(group.path))")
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
    static let headerGap: CGFloat = 5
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
        let help = collapsed ? "Expand Session" : "Collapse Session"
        HStack(spacing: 2) {
            Text(label)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(theme.secondaryText)
                .lineLimit(1)
                .padding(.leading, 6)
            Spacer(minLength: 0)
            ToolbarIconButton(symbol: "plus", title: "New Tab", width: 22, height: 18, symbolSize: 11) {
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
    let tab: KoreTabRef
    var twoLine = false
    @State private var hovering = false
    @State private var isDropTargeted = false

    var body: some View {
        let window = model.window(tab)
        let focused = (window?.focusedBlockID ?? window?.blockIDs.first).flatMap(model.block)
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
                    Image(systemName: PaneTitle.glyph(focused))
                        .font(.system(size: 12))
                        .foregroundStyle(stateDotColor(state) ?? theme.secondaryText)
                        .frame(width: 16, height: 16)
                    if isUnread {
                        Circle()
                            .fill(Color.accentColor)
                            .frame(width: 6, height: 6)
                            .offset(x: 2, y: -1)
                    }
                }
                VStack(alignment: .leading, spacing: 1.5) {
                    Text(title)
                        .font(.system(size: 12.5, weight: (isUnread || selected) ? .semibold : .regular))
                        .foregroundStyle(theme.primaryText)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    if twoLine {
                        let cwd = PaneTitle.cwd(focused) ?? ""
                        let sub = [model.sessionLabel(tab.sessionID), state?.chineseTitle ?? "", cwd]
                            .filter { !$0.isEmpty }
                            .joined(separator: " · ")
                        Text(sub)
                            .font(.system(size: 10.5))
                            .foregroundStyle(theme.secondaryText)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 2)
                if hovering {
                    ToolbarIconButton(symbol: "xmark", title: "Close Tab",
                                      tooltip: "Close Tab", width: 16, height: 16, symbolSize: 9) {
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
            RowCapsule(selected: selected, hovering: hovering, cardStyle: twoLine)
                .padding(.vertical, -1)
        }
        .overlay(
            RoundedRectangle(cornerRadius: SidebarMetrics.capsuleRadius, style: .continuous)
                .strokeBorder(isDropTargeted ? Color.accentColor : Color.clear, lineWidth: 1.5)
        )
        .contentShape(Rectangle())
        .onTapGesture(count: 2) {
            model.select(tab: tab)
            WorkspaceActions.shared.perform("client.tab.rename")
        }
        .onTapGesture {
            model.select(tab: tab)
            shell.mainView = .workspace
        }
        .rexPreview(title)
        .onHover { hovering = $0 }
        .draggable(tab.transferPayload)
        .dropDestination(for: String.self) { items, _ in
            guard let payload = items.first, let source = KoreTabRef.fromTransferPayload(payload),
                  source != tab else { return false }
            model.dropTab(source, onto: tab)
            return true
        } isTargeted: { isDropTargeted = $0 }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(Text(title))
        .accessibilityValue(Text(state?.title ?? ""))
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
        .padding(.horizontal, SidebarMetrics.capsuleInset)
        .padding(.bottom, twoLine ? 4 : (SidebarMetrics.rowPitch - SidebarMetrics.rowHeight))
        .contextMenu { SidebarMenus.TabRow(tab: tab) }
    }

    private func stateDotColor(_ state: ActivityState?) -> Color? {
        switch state {
        case .blocked: return .orange
        case .error: return .red
        case .working: return Color(red: 74/255, green: 123/255, blue: 255/255)
        case .done: return .green
        default: return nil
        }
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
            ProgressView().controlSize(.mini).help("In Progress")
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
            .help("Progress: \(max(0, progress.progress))%")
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
                .help("Last command succeeded (exit 0)")
        } else {
            Text("\(code)")
                .font(.system(size: 9, weight: .semibold, design: .monospaced))
                .padding(.horizontal, 5)
                .padding(.vertical, 1)
                .background(Color.red.opacity(0.18), in: Capsule())
                .foregroundStyle(.red)
                .help("Last command exited with \(code)")
        }
    }
}

private struct RowCapsule: View {
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorScheme) private var scheme
    let selected: Bool
    let hovering: Bool
    var cardStyle: Bool = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: SidebarMetrics.capsuleRadius, style: .continuous)
        if selected {
            if style == .glass, !reduceTransparency, #available(macOS 26.0, *) {
                Color.clear.glassEffect(.regular, in: shape)
            } else {
                shape.fill(ShellColors.selectedRow(scheme))
            }
        } else if cardStyle {
            shape.fill(scheme == .dark ? Color.white.opacity(hovering ? 0.08 : 0.045) : Color.black.opacity(hovering ? 0.06 : 0.03))
        } else if hovering {
            shape.fill(scheme == .dark ? Color.white.opacity(0.06) : Color.black.opacity(0.045))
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

    var chineseTitle: String {
        switch self {
        case .blocked: return "等待处理"
        case .error: return "异常"
        case .working: return "运行中"
        case .done: return "已完成"
        case .idle: return "空闲"
        }
    }
}

struct ActivityBadge: View {
    let state: ActivityState
    var body: some View {
        switch state {
        case .working:
            ProgressView().controlSize(.mini).help("运行中")
        case .done:
            Circle().fill(Color.green).frame(width: 7, height: 7).help("已完成")
        default:
            Text(state.chineseTitle)
                .font(.system(size: 10, weight: .semibold))
                .padding(.horizontal, 6).padding(.vertical, 1)
                .background(state == .blocked ? Color.orange.opacity(0.2) : Color.red.opacity(0.18), in: Capsule())
                .foregroundStyle(state == .blocked ? Color.orange : Color.red)
        }
    }
}

/// Activity mode list grouped into 需要处理 (blocked/error) → 运行中 (working) → 已完成 (done) → 空闲 (idle).
private struct ActivityList: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let query: String

    private enum Bucket: String, CaseIterable {
        case attention = "需要处理"
        case working = "运行中"
        case done = "已完成"
        case idle = "空闲"

        var tint: Color {
            switch self {
            case .attention: return .orange
            case .working: return Color(red: 74/255, green: 123/255, blue: 255/255)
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
            Text(q.isEmpty ? "暂无活动会话" : "没有匹配的活动")
                .font(.system(size: 12)).foregroundStyle(theme.tertiaryText)
                .padding(.leading, 18).padding(.top, 14)
        }
        ForEach(Array(populated.enumerated()), id: \.element) { index, b in
            let key = "activity:\(b.rawValue)"
            let rows = items.filter { $0.1 == b }.map(\.0)
            ActivityGroupHeader(title: b.rawValue, count: rows.count, tint: b.tint, key: key, first: index == 0)
            if !shell.collapsedSessions.contains(key) {
                ForEach(rows, id: \.self) { tab in
                    TabRow(tab: tab, twoLine: true)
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
        let help = collapsed ? "Expand Section" : "Collapse Section"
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
