#if os(macOS)
import SwiftUI
import KoreDesign
import KoreProtocol

/// Web-style Overview Dashboard (`v2/web/src/views/OverviewView.tsx`) rendered in
/// official Apple Liquid Glass:
/// - Liquid Glass header bar with status filter pills (`全部 / 等待处理 / 运行中 / 已完成 / 空闲`),
///   host filter pills, Refresh, and `+ 新建终端` CTA
/// - Liquid Glass Host Summary cards (name, online dot, transport badge, session/block counts, quick `+`)
/// - Liquid Glass Session/Pane cards grid grouped by host with 1-click jump straight into `.workspace`
struct OverviewDashboardView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme
    @Environment(\.shellTitlebarReserve) private var titlebarReserve

    enum StatusFilter: String, CaseIterable, Identifiable {
        case all
        case attention
        case working
        case done
        case idle

        var id: String { rawValue }
    }

    @State private var statusFilter: StatusFilter = .all
    @State private var hostFilterID: String? = nil
    @State private var refreshing = false
    @State private var spawning = false
    @State private var contentWidth: CGFloat = 900
    @Namespace private var filterNS
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private struct OverviewItem: Identifiable {
        let id: String
        let tab: KoreTabRef
        let blockID: String?
        let block: KorePaneInfo?
        let title: String
        let sessionLabel: String
        let hostKey: String
        let hostLabel: String
        let cwd: String?
        let state: ActivityState
        let paneCount: Int
    }

    private var allItems: [OverviewItem] {
        let activeHostKey = model.activeHostID ?? model.host?.hostID ?? "local"
        let activeHostName = model.friendlyHostLabel(for: nil) ?? ShellL10n.tr("overview.local_host")

        return model.tabOrder.map { tab in
            let win = model.window(tab)
            let repID = model.representativeBlock(of: tab)
            let repBlock = repID.flatMap(model.block)
            let title = win.map { SidebarText.tabTitle($0, in: model) } ?? tab.windowID
            let sessionLabel = model.sessionLabel(tab.sessionID)
            let isLocalBlock = repBlock?.hostID.map { model.isLocalDaemonHostID($0) } ?? true
            let hKey = isLocalBlock ? activeHostKey : (repBlock?.hostID ?? activeHostKey)
            let hLabel = model.friendlyHostLabel(for: repBlock?.hostID) ?? activeHostName
            let state = ActivityState(window: win, in: model) ?? .idle
            return OverviewItem(
                id: "\(tab.sessionID)::\(tab.windowID)",
                tab: tab,
                blockID: repID,
                block: repBlock,
                title: title,
                sessionLabel: sessionLabel,
                hostKey: hKey,
                hostLabel: hLabel,
                cwd: PaneTitle.cwd(repBlock),
                state: state,
                paneCount: win?.blockIDs.count ?? 1
            )
        }
    }

    private func matches(_ item: OverviewItem, filter: StatusFilter) -> Bool {
        switch filter {
        case .all: return true
        case .attention: return item.state == .blocked || item.state == .error
        case .working: return item.state == .working
        case .done: return item.state == .done
        case .idle: return item.state == .idle
        }
    }

    private var filteredItems: [OverviewItem] {
        allItems.filter { item in
            if let hostFilterID, item.hostKey != hostFilterID { return false }
            return matches(item, filter: statusFilter)
        }
        .sorted { lhs, rhs in
            if lhs.state != rhs.state { return lhs.state < rhs.state }
            return lhs.title.localizedCaseInsensitiveCompare(rhs.title) == .orderedAscending
        }
    }

    private func count(for filter: StatusFilter) -> Int {
        allItems.filter { item in
            if let hostFilterID, item.hostKey != hostFilterID { return false }
            return matches(item, filter: filter)
        }.count
    }

    private struct HostSummary: Identifiable {
        let id: String
        let profileID: String?
        let label: String
        let transport: String
        let online: Bool
        let sessionCount: Int
        let paneCount: Int
    }

    private var hostSummaries: [HostSummary] {
        if model.hosts.isEmpty {
            let name = model.friendlyHostLabel(for: nil) ?? ShellL10n.tr("overview.current_host")
            return [
                HostSummary(
                    id: model.host?.hostID ?? "local",
                    profileID: nil,
                    label: name,
                    transport: transportBadge(for: model.address),
                    online: model.connected && model.host?.online != false,
                    sessionCount: model.sessions.count,
                    paneCount: model.allPaneIDs.count
                )
            ]
        }
        return KoreHostDirectory.ordered(model.hosts, active: model.activeHostID).map { profile in
            let isActive = model.activeHostID == profile.id && model.connected
            let pooled = model.hostPool.session(for: profile.id)
            let online = isActive || pooled?.state == .connected
            let sCount = isActive ? model.sessions.count : (pooled?.sessions.count ?? 0)
            let pCount = isActive ? model.allPaneIDs.count : (pooled?.views.values.flatMap { $0.windows.flatMap(\.blockIDs) }.count ?? 0)
            return HostSummary(
                id: profile.id,
                profileID: profile.id,
                label: profile.label,
                transport: transportBadge(for: profile.primaryEndpoint ?? ""),
                online: online,
                sessionCount: sCount,
                paneCount: pCount
            )
        }
    }

    private var groupedByHost: [(hostKey: String, hostLabel: String, items: [OverviewItem])] {
        var order: [String] = []
        var labels: [String: String] = [:]
        var map: [String: [OverviewItem]] = [:]
        for item in filteredItems {
            if map[item.hostKey] == nil {
                order.append(item.hostKey)
                labels[item.hostKey] = item.hostLabel
            }
            map[item.hostKey, default: []].append(item)
        }
        return order.map { key in (key, labels[key] ?? key, map[key] ?? []) }
    }

    var body: some View {
        let horizontalPad: CGFloat = contentWidth < 520 ? 12 : 20
        let gridMinWidth: CGFloat = min(240, max(160, contentWidth - horizontalPad * 2))
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                // Header toolbar
                headerBar

                // Live `/api/v2/sysinfo` Host Telemetry Card (calm non-glass content surface)
                LiveWorkspaceTelemetryCard(
                    layoutMode: .automatic,
                    onNewTerminal: {
                        shell.newTerminalDefaultCwd = nil
                        shell.showNewTerminalPopover = true
                    }
                )

                // Multi-host Summary strip (when multiple hosts exist)
                if hostSummaries.count > 1 {
                    hostSummaryStrip
                }

                // Session / Pane cards grid
                if filteredItems.isEmpty {
                    emptyStateCard
                } else {
                    VStack(alignment: .leading, spacing: 18) {
                        ForEach(groupedByHost, id: \.hostKey) { group in
                            VStack(alignment: .leading, spacing: 10) {
                                HStack(spacing: 8) {
                                    Circle()
                                        .fill(Color.green)
                                        .frame(width: 7, height: 7)
                                    Text(group.hostLabel)
                                        .font(.system(size: 13.5, weight: .semibold))
                                        .foregroundStyle(theme.primaryText)
                                    Text(ShellL10n.tr("overview.tabs_count", group.items.count))
                                        .font(.system(size: 11.5, design: .monospaced))
                                        .foregroundStyle(theme.secondaryText)
                                        .monospacedDigit()
                                        .contentTransition(.numericText(value: Double(group.items.count)))
                                    Spacer()
                                }
                                .padding(.horizontal, 4)

                                LazyVGrid(
                                    columns: [GridItem(.adaptive(minimum: gridMinWidth, maximum: 420), spacing: 12)],
                                    spacing: 12
                                ) {
                                    ForEach(Array(group.items.enumerated()), id: \.element.id) { idx, item in
                                        sessionCard(item)
                                            .transition(.opacity.combined(with: .scale(scale: 0.97)))
                                            .animation(
                                                reduceMotion ? nil : .spring(response: 0.28, dampingFraction: 0.86)
                                                    .delay(Double(min(idx, 8)) * 0.025),
                                                value: group.items.count
                                            )
                                    }
                                }
                            }
                        }
                    }
                }
            }
            .padding(.horizontal, horizontalPad)
            .padding(.top, titlebarReserve > 0 ? 48 : 16)
            .padding(.bottom, 24)
            .frame(maxWidth: 1280, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .koreScrollEdgeSoft(.vertical)
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { w in
            if w > 0 { contentWidth = w }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: - Header Bar

    @ViewBuilder
    private var headerBar: some View {
        if contentWidth < 780 {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    overviewTitleView
                    Spacer(minLength: 4)
                    overviewTrailingActions
                }
                overviewFilterPills
            }
        } else {
            HStack(spacing: 10) {
                overviewTitleView
                overviewFilterPills
                Spacer(minLength: 4)
                overviewTrailingActions
            }
        }
    }

    private var overviewTitleView: some View {
        HStack(spacing: 8) {
            Image(systemName: "square.grid.2x2")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(Color.accentColor)
            Text(ShellL10n.tr("overview.title"))
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(theme.primaryText)
                .lineLimit(1)
                .fixedSize(horizontal: true, vertical: false)
        }
    }

    private func localizedFilterLabel(_ filter: StatusFilter) -> String {
        switch filter {
        case .all: return ShellL10n.tr("overview.filter.all")
        case .attention: return ShellL10n.tr("overview.filter.attention")
        case .working: return ShellL10n.tr("overview.filter.working")
        case .done: return ShellL10n.tr("overview.filter.done")
        case .idle: return ShellL10n.tr("overview.filter.idle")
        }
    }

    private var overviewFilterPills: some View {
        // Calm neutral status filter capsules with shared-element gliding selection highlight
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 4) {
                ForEach(StatusFilter.allCases) { filter in
                    let active = statusFilter == filter
                    let cnt = count(for: filter)
                    Button {
                        withAnimation(reduceMotion ? nil : .spring(response: 0.24, dampingFraction: 0.86)) {
                            statusFilter = active && filter != .all ? .all : filter
                        }
                    } label: {
                        HStack(spacing: 5) {
                            if let dot = filterDotColor(filter), cnt > 0 {
                                Circle().fill(dot).frame(width: 6, height: 6)
                            }
                            Text(localizedFilterLabel(filter))
                                .font(.system(size: 12, weight: active ? .semibold : .medium))
                                .lineLimit(1)
                            Text("\(cnt)")
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(active ? theme.primaryText : theme.tertiaryText)
                                .monospacedDigit()
                                .contentTransition(.numericText(value: Double(cnt)))
                        }
                        .padding(.horizontal, 11)
                        .frame(height: 27)
                        .background {
                            if active {
                                Capsule()
                                    .fill(Color.accentColor.opacity(scheme == .dark ? 0.20 : 0.14))
                                    .overlay(
                                        Capsule().strokeBorder(Color.accentColor.opacity(0.35), lineWidth: 0.5)
                                    )
                                    .matchedGeometryEffect(id: "overview-filter-pill", in: filterNS)
                            } else {
                                Capsule()
                                    .fill(ShellColors.chromeControl(scheme))
                                    .overlay(
                                        Capsule().strokeBorder(ShellColors.cardBorder(scheme).opacity(0.75), lineWidth: 0.5)
                                    )
                            }
                        }
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(active ? theme.primaryText : theme.secondaryText)
                }
            }
        }
    }

    private var overviewTrailingActions: some View {
        // Trailing CTAs in GlassEffectContainer
        KoreGlassContainer(spacing: 6) {
            HStack(spacing: 6) {
                if statusFilter != .all || hostFilterID != nil {
                    Button {
                        withAnimation(reduceMotion ? nil : .spring(response: 0.24, dampingFraction: 0.86)) {
                            statusFilter = .all
                            hostFilterID = nil
                        }
                    } label: {
                        Label(ShellL10n.tr("overview.clear_filters"), systemImage: "xmark")
                            .font(.system(size: 11.5, weight: .medium))
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                            .padding(.horizontal, 10)
                            .frame(height: 28)
                    }
                    .koreGlassButton()
                }

                Button {
                    Task {
                        refreshing = true
                        await model.refresh()
                        refreshing = false
                    }
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 11.5, weight: .medium))
                        if contentWidth >= 420 {
                            Text(ShellL10n.tr("overview.refresh"))
                                .font(.system(size: 12, weight: .medium))
                                .lineLimit(1)
                                .fixedSize(horizontal: true, vertical: false)
                        }
                    }
                    .padding(.horizontal, 10)
                    .frame(height: 28)
                }
                .koreGlassButton()
                .disabled(refreshing)
                .help(ShellL10n.tr("overview.refresh.help"))

                Button {
                    shell.newTerminalDefaultCwd = nil
                    shell.showNewTerminalPopover = true
                } label: {
                    HStack(spacing: 5) {
                        if spawning {
                            ProgressView().controlSize(.mini)
                        } else {
                            Image(systemName: "plus")
                                .font(.system(size: 11.5, weight: .semibold))
                        }
                        Text(ShellL10n.tr("overview.new_terminal"))
                            .font(.system(size: 12, weight: .semibold))
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                    .padding(.horizontal, 12)
                    .frame(height: 28)
                }
                .koreGlassButton(prominent: true)
                .disabled(spawning || !model.connected)
            }
        }
    }

    // MARK: - Host Summary Cards

    private var hostSummaryStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 10) {
                if hostSummaries.count > 1 {
                    let allSelected = hostFilterID == nil
                    Button {
                        hostFilterID = nil
                    } label: {
                        VStack(alignment: .leading, spacing: 5) {
                            HStack(spacing: 6) {
                                Image(systemName: "square.stack.3d.up")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(Color.accentColor)
                                Text(ShellL10n.tr("overview.all_hosts"))
                                    .font(.system(size: 12.5, weight: .semibold))
                                    .foregroundStyle(theme.primaryText)
                            }
                            Text(ShellL10n.tr("overview.hosts_tabs_summary", hostSummaries.count, allItems.count))
                                .font(.system(size: 11))
                                .foregroundStyle(theme.secondaryText)
                        }
                        .padding(.horizontal, 14)
                        .padding(.vertical, 11)
                        .frame(minWidth: 150, alignment: .leading)
                        .background(ShellColors.cardSurface(scheme), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 14, style: .continuous)
                                .strokeBorder(allSelected ? Color.accentColor.opacity(0.55) : ShellColors.cardBorder(scheme), lineWidth: allSelected ? 1.0 : 0.5)
                        )
                        .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }

                ForEach(hostSummaries) { host in
                    let selected = hostFilterID == host.id
                    HStack(spacing: 10) {
                        Button {
                            if let pid = host.profileID, model.activeHostID != pid {
                                Task { await model.connect(toHost: pid) }
                            } else {
                                hostFilterID = selected ? nil : host.id
                            }
                        } label: {
                            VStack(alignment: .leading, spacing: 5) {
                                HStack(spacing: 6) {
                                    Circle()
                                        .fill(host.online ? Color.green : Color.secondary.opacity(0.5))
                                        .frame(width: 7, height: 7)
                                    Text(host.label)
                                        .font(.system(size: 13, weight: .semibold))
                                        .foregroundStyle(theme.primaryText)
                                        .lineLimit(1)
                                    Text(host.transport)
                                        .font(.system(size: 9.5, weight: .semibold, design: .monospaced))
                                        .foregroundStyle(theme.secondaryText)
                                        .padding(.horizontal, 5)
                                        .padding(.vertical, 1.5)
                                        .background(Color.primary.opacity(0.06), in: Capsule())
                                }
                                Text(ShellL10n.tr("overview.host_sessions_panes", host.sessionCount, host.paneCount))
                                    .font(.system(size: 11, design: .monospaced))
                                    .foregroundStyle(theme.secondaryText)
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)

                        Button {
                            Task {
                                spawning = true
                                defer { spawning = false }
                                if await model.launchTerminal(hostID: host.profileID) {
                                    shell.mainView = .workspace
                                }
                            }
                        } label: {
                            Image(systemName: "plus")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(theme.secondaryText)
                                .frame(width: 26, height: 26)
                                .background(ShellColors.chromeControl(scheme), in: Circle())
                        }
                        .buttonStyle(.plain)
                        .help(ShellL10n.tr("overview.new_terminal_on_host", host.label))
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .frame(minWidth: 210, alignment: .leading)
                    .background(ShellColors.cardSurface(scheme), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .strokeBorder(selected ? Color.accentColor.opacity(0.55) : ShellColors.cardBorder(scheme), lineWidth: selected ? 1.0 : 0.5)
                    )
                }
            }
        }
    }

    // MARK: - Session / Pane Card

    private func sessionCard(_ item: OverviewItem) -> some View {
        let isSelected = model.selectedTab == item.tab
        return Button {
            model.select(tab: item.tab)
            if let bid = item.blockID { model.select(block: bid) }
            shell.mainView = .workspace
        } label: {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 9) {
                    ZStack {
                        let brand = KoreAgentBrand(block: item.block)
                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                            .fill(brand == .shell
                                  ? Color.primary.opacity(scheme == .dark ? 0.10 : 0.06)
                                  : brand.brandColor.opacity(scheme == .dark ? 0.18 : 0.12))
                        KoreAgentBrandIcon(
                            brand: brand,
                            size: 16,
                            monochromeColor: brand == .shell ? (statusColor(item.state) ?? theme.primaryText) : nil
                        )
                    }
                    .frame(width: 30, height: 30)

                    VStack(alignment: .leading, spacing: 2) {
                        Text(item.title)
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(theme.primaryText)
                            .lineLimit(1)
                        Text(item.sessionLabel)
                            .font(.system(size: 11))
                            .foregroundStyle(theme.secondaryText)
                            .lineLimit(1)
                    }

                    Spacer(minLength: 4)

                    statusPill(item.state)
                }

                HStack(spacing: 6) {
                    if let cwd = item.cwd, !cwd.isEmpty {
                        HStack(spacing: 4) {
                            Image(systemName: "folder")
                                .font(.system(size: 10))
                            Text(cwd)
                                .font(.system(size: 11, design: .monospaced))
                                .lineLimit(1)
                        }
                        .foregroundStyle(theme.secondaryText)
                    } else {
                        Text(ShellL10n.tr("overview.shell_terminal"))
                            .font(.system(size: 11))
                            .foregroundStyle(theme.tertiaryText)
                    }

                    Spacer(minLength: 4)

                    if item.paneCount > 1 {
                        Text(ShellL10n.tr("overview.panes_short", item.paneCount))
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(theme.tertiaryText)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Color.primary.opacity(0.06), in: Capsule())
                    }
                }
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(ShellColors.cardSurface(scheme), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .strokeBorder(
                        isSelected ? Color.accentColor.opacity(0.55) : ShellColors.cardBorder(scheme),
                        lineWidth: isSelected ? 1.0 : 0.5
                    )
            )
            .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
        .buttonStyle(.plain)
    }

    private var emptyStateCard: some View {
        VStack(spacing: 12) {
            Image(systemName: "terminal")
                .font(.system(size: 32, weight: .light))
                .foregroundStyle(theme.tertiaryText)
            Text(statusFilter != .all || hostFilterID != nil ? ShellL10n.tr("overview.empty.filtered") : ShellL10n.tr("overview.empty.all"))
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(theme.primaryText)
            Text(ShellL10n.tr("overview.empty.subtitle"))
                .font(.system(size: 12))
                .foregroundStyle(theme.secondaryText)
            if statusFilter != .all || hostFilterID != nil {
                Button(ShellL10n.tr("overview.clear_filters")) {
                    statusFilter = .all
                    hostFilterID = nil
                }
                .koreGlassButton()
            } else {
                Button {
                    shell.newTerminalDefaultCwd = nil
                    shell.showNewTerminalPopover = true
                } label: {
                    Label(ShellL10n.tr("overview.new_terminal"), systemImage: "plus")
                }
                .koreGlassButton(prominent: true)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 48)
        .background(ShellColors.cardSurface(scheme), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(ShellColors.cardBorder(scheme), lineWidth: 0.5)
        )
    }

    // MARK: - Helpers

    private func filterDotColor(_ filter: StatusFilter) -> Color? {
        switch filter {
        case .all: return nil
        case .attention: return .orange
        case .working: return ShellColors.workingAccent
        case .done: return .green
        case .idle: return nil
        }
    }

    private func statusColor(_ state: ActivityState) -> Color? {
        switch state {
        case .blocked: return .orange
        case .error: return .red
        case .working: return ShellColors.workingAccent
        case .done: return .green
        case .idle: return nil
        }
    }

    @ViewBuilder
    private func statusPill(_ state: ActivityState) -> some View {
        // Reserve status pills strictly for active/blocked/error/done states; idle stays calm.
        if state != .idle {
            let label: String = switch state {
            case .blocked: ShellL10n.tr("activity.blocked")
            case .error: ShellL10n.tr("activity.error")
            case .working: ShellL10n.tr("activity.working")
            case .done: ShellL10n.tr("activity.done")
            case .idle: ""
            }
            let color: Color = switch state {
            case .blocked: .orange
            case .error: .red
            case .working: ShellColors.workingAccent
            case .done: .green
            case .idle: .secondary
            }
            HStack(spacing: 4) {
                Circle().fill(color).frame(width: 6, height: 6)
                Text(label)
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(color)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .background(color.opacity(0.14), in: Capsule())
        }
    }

    private func transportBadge(for raw: String) -> String {
        let lower = raw.lowercased()
        if lower.hasPrefix("https://") { return "HTTPS" }
        if lower.hasPrefix("http://") { return "HTTP" }
        if lower.hasPrefix("ssh://") { return "SSH" }
        if lower.hasPrefix("mosh://") { return "MOSH" }
        if lower.hasPrefix("relay://") { return "RELAY" }
        if lower.hasPrefix("unix://") { return "UNIX" }
        return "DIRECT"
    }
}
#endif
