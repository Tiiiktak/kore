#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol

enum IOSSessionFilter: String, CaseIterable, Identifiable {
    case all = "All"
    case attention = "Needs Attention"
    case working = "Working"

    var id: String { rawValue }
}

/// One tab row: a window of a session, shown by the pane it opens on.
struct IOSTabRow: Equatable {
    let tab: KoreTabRef
    let paneID: String
    let paneCount: Int
}

/// iOS & iPadOS Host → Session → Tab list matching rex-ios-ui-spec §2.1 & §2.2.
///
/// - `.iphoneCard`: `#F2F2F7` / `#000000` grouped canvas, `#FFFFFF` / `#1C1C1E` `22pt` rounded cards,
///   `0.5pt` `#E5E5EA` hairline dividers inset `56pt`, trailing `chevron.right`.
/// - `.ipadSidebar`: flat sidebar canvas (`#F2F2F7` / `#111215`), no outer white cards,
///   `14pt` pill selection fill (`#DCDCE2` / `#2C2C2E`), no chevrons.
struct IOSSessionsListView: View {
    enum PresentationStyle {
        case iphoneCard
        case ipadSidebar
    }

    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var unreadTracker = IOSUnreadTracker.shared
    @ObservedObject private var lifecycle = IOSAppLifecycleCoordinator.shared
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme
    @Environment(\.scenePhase) private var scenePhase

    let style: PresentationStyle
    let initialAgentFocus: Bool
    let selectedBlockID: String?
    let onSelectBlock: (String) -> Void
    let onOpenSettings: () -> Void
    let onOpenConnect: () -> Void
    var onSearchFocusChange: ((Bool) -> Void)? = nil

    @State private var isAgentFocusActive: Bool
    @State private var collapsedSessions: Set<String> = []
    @State private var isSearchVisible = false
    @State private var searchText = ""
    @State private var statusFilter: IOSSessionFilter = .all
    @State private var showFilterSheet = false
    @FocusState private var isSearchFieldFocused: Bool

    init(
        style: PresentationStyle,
        initialAgentFocus: Bool = false,
        selectedBlockID: String? = nil,
        onSelectBlock: @escaping (String) -> Void,
        onOpenSettings: @escaping () -> Void,
        onOpenConnect: @escaping () -> Void,
        onSearchFocusChange: ((Bool) -> Void)? = nil
    ) {
        self.style = style
        self.initialAgentFocus = initialAgentFocus
        self.selectedBlockID = selectedBlockID
        self._isAgentFocusActive = State(initialValue: initialAgentFocus)
        self.onSelectBlock = onSelectBlock
        self.onOpenSettings = onOpenSettings
        self.onOpenConnect = onOpenConnect
        self.onSearchFocusChange = onSearchFocusChange
    }

    private var canvasBackground: Color {
        switch style {
        case .iphoneCard:
            return colorScheme == .dark
                ? Color(koreHex: KorePalette.groupedCanvasDark)
                : Color(koreHex: KorePalette.groupedCanvasLight)
        case .ipadSidebar:
            return colorScheme == .dark
                ? Color(koreHex: KorePalette.sidebarDark)
                : Color(koreHex: KorePalette.sidebarLight)
        }
    }

    private var cardBackground: Color {
        colorScheme == .dark
            ? Color(koreHex: KorePalette.cardDark)
            : Color(koreHex: KorePalette.cardLight)
    }

    private var outerHorizontalPadding: CGFloat {
        style == .iphoneCard ? 16 : 12
    }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                if isSearchVisible {
                    searchFieldBar
                        .padding(.bottom, 12)
                }

                if statusFilter != .all {
                    activeFilterChip
                        .padding(.bottom, 10)
                }

                if let error = model.error {
                    errorBanner(error)
                        .padding(.bottom, 12)
                }

                if !model.connected {
                    disconnectedState
                } else if visibleSessions.isEmpty {
                    emptyState
                } else {
                    hostGroupSection
                }
            }
            .padding(.horizontal, outerHorizontalPadding)
            .padding(.top, style == .iphoneCard ? 8 : 6)
            .padding(.bottom, 20)
        }
        .background(canvasBackground.ignoresSafeArea())
        .koreScrollEdgeSoft(.bottom)
        .sessionsBottomDock(
            isAgentFocusActive: $isAgentFocusActive,
            isSearchActive: isSearchVisible || !searchText.isEmpty,
            isFilterActive: statusFilter != .all,
            onSettings: onOpenSettings,
            onSearch: {
                withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                    isSearchVisible.toggle()
                    if !isSearchVisible {
                        searchText = ""
                        isSearchFieldFocused = false
                        onSearchFocusChange?(false)
                    }
                }
            },
            onFilter: { showFilterSheet = true }
        )
        .onChange(of: isSearchFieldFocused) { _, focused in
            onSearchFocusChange?(focused)
        }
        .onDisappear {
            onSearchFocusChange?(false)
        }
        .confirmationDialog("Filter Tabs", isPresented: $showFilterSheet, titleVisibility: .visible) {
            ForEach(IOSSessionFilter.allCases) { filter in
                Button(filter == statusFilter ? "✓ \(filter.rawValue)" : filter.rawValue) {
                    statusFilter = filter
                }
            }
            Button("Cancel", role: .cancel) {}
        }
    }

    // MARK: - Filtering

    private var hasExplicitCodingAgents: Bool {
        model.allPaneIDs.contains { IOSProgramKind(block: model.block($0)).isCodingAgent }
    }

    /// The tabs (windows) of `session` that pass the search, filter and
    /// Agent Focus, each with the pane its row shows.
    private func filteredTabs(in session: String) -> [IOSTabRow] {
        let query = searchText.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return model.tabs(in: session).compactMap { tab -> IOSTabRow? in
            guard let pane = model.representativeBlock(of: tab), let block = model.block(pane) else { return nil }
            let panes = model.window(tab)?.blockIDs ?? [pane]
            let state = IOSActivityState(block: block, pane: model.livePanes.paneState(for: pane))

            if isAgentFocusActive && hasExplicitCodingAgents {
                guard panes.contains(where: { IOSProgramKind(block: model.block($0)).isCodingAgent }) else { return nil }
            }

            switch statusFilter {
            case .all:
                break
            case .attention:
                guard panes.contains(where: { unreadTracker.hasUnreadAttention(block: model.block($0), pane: model.livePanes.paneState(for: $0)) }) else { return nil }
            case .working:
                if state != .working { return nil }
            }

            if !query.isEmpty {
                let fields = [
                    IOSBlockPresentation.tabTitle(tab, model: model),
                    IOSBlockPresentation.abbreviatedCwd(block) ?? "",
                    IOSBlockPresentation.sessionTitle(session, model: model),
                    IOSBlockPresentation.taskSummary(block: block, state: state),
                ]
                guard fields.contains(where: { $0.lowercased().contains(query) }) else { return nil }
            }

            return IOSTabRow(tab: tab, paneID: pane, paneCount: panes.count)
        }
    }

    private var visibleSessions: [(session: String, rows: [IOSTabRow])] {
        model.sessions.compactMap { session in
            let rows = filteredTabs(in: session)
            guard !rows.isEmpty else { return nil }
            return (session, rows)
        }
    }

    // MARK: - Host & Session Sections

    private var hostGroupSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            hostHeaderRow

            VStack(alignment: .leading, spacing: 16) {
                ForEach(visibleSessions, id: \.session) { group in
                    sessionSubSection(session: group.session, rows: group.rows)
                }
            }
        }
    }

    private var hostHeaderRow: some View {
        HStack(spacing: 10) {
            Image(systemName: IOSBlockPresentation.hostDeviceSymbol(model.host))
                .font(.system(size: 18, weight: .regular))
                .foregroundStyle(colorScheme == .dark ? Color(koreHex: KorePalette.textSecondaryDark) : Color(koreHex: KorePalette.textSecondaryLight))
                .frame(width: 22, alignment: .center)

            Text(IOSBlockPresentation.hostDisplayName(model.host))
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(colorScheme == .dark ? Color(koreHex: KorePalette.textPrimaryDark) : Color(koreHex: KorePalette.textPrimaryLight))
                .lineLimit(1)

            Spacer(minLength: 8)

            Menu {
                Button {
                    Task { await model.newSession() }
                } label: {
                    Label("New Session", systemImage: "plus")
                }

                Button {
                    Task { await model.refresh() }
                } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }

                Divider()

                Button {
                    onOpenConnect()
                } label: {
                    Label("Connect to Remote Host…", systemImage: "network")
                }

                if model.connected {
                    Button(role: .destructive) {
                        IOSAppLifecycleCoordinator.shared.markUserDisconnected()
                        IOSHostStore.shared.didDisconnect()
                        model.disconnect()
                    } label: {
                        Label("Disconnect", systemImage: "eject")
                    }
                }
            } label: {
                Image(systemName: "ellipsis")
                    .font(.system(size: 18, weight: .regular))
                    .foregroundStyle(colorScheme == .dark ? Color(koreHex: KorePalette.textSecondaryDark) : Color(koreHex: KorePalette.textSecondaryLight))
                    .frame(width: 32, height: 32)
                    .contentShape(Rectangle())
            }
            .accessibilityLabel("Host Menu")
        }
        .padding(.horizontal, 4)
        .frame(height: 32)
    }

    private func sessionSubSection(session: String, rows: [IOSTabRow]) -> some View {
        let isCollapsed = collapsedSessions.contains(session)
        return VStack(alignment: .leading, spacing: 6) {
            sessionHeaderRow(session: session, isCollapsed: isCollapsed)

            if !isCollapsed {
                if style == .iphoneCard {
                    VStack(spacing: 0) {
                        ForEach(Array(rows.enumerated()), id: \.element.tab) { index, row in
                            tabRow(row)
                            if index < rows.count - 1 {
                                Rectangle()
                                    .fill(colorScheme == .dark ? Color.white.opacity(0.10) : Color(koreHex: KorePalette.hairlineLight))
                                    .frame(height: 0.5)
                                    .padding(.leading, 56)
                            }
                        }
                    }
                    .background(cardBackground, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
                    .clipShape(RoundedRectangle(cornerRadius: 22, style: .continuous))
                } else {
                    VStack(spacing: 2) {
                        ForEach(rows, id: \.tab) { row in
                            tabRow(row)
                        }
                    }
                }
            }
        }
    }

    private func sessionHeaderRow(session: String, isCollapsed: Bool) -> some View {
        let sectionTitle = IOSBlockPresentation.sessionTitle(session, model: model)
        return HStack(spacing: 8) {
            Text(sectionTitle)
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(colorScheme == .dark ? Color(koreHex: KorePalette.textSecondaryDark) : Color(koreHex: KorePalette.textSecondaryLight))
                .lineLimit(1)

            Spacer(minLength: 8)

            HStack(spacing: 12) {
                Button {
                    Task { await model.newTab(in: session) }
                } label: {
                    Image(systemName: "plus.circle")
                        .font(.system(size: 18, weight: .regular))
                        .foregroundStyle(colorScheme == .dark ? Color(koreHex: KorePalette.textSecondaryDark) : Color(koreHex: KorePalette.textSecondaryLight))
                }
                .buttonStyle(.plain)
                .accessibilityLabel("New Tab in Session")

                Button {
                    withAnimation(.spring(response: 0.25, dampingFraction: 0.88)) {
                        if isCollapsed {
                            collapsedSessions.remove(session)
                        } else {
                            collapsedSessions.insert(session)
                        }
                    }
                } label: {
                    Image(systemName: "chevron.down")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(colorScheme == .dark ? Color(koreHex: KorePalette.textSecondaryDark) : Color(koreHex: KorePalette.textSecondaryLight))
                        .rotationEffect(.degrees(isCollapsed ? -90 : 0))
                        .frame(width: 20, height: 20)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(isCollapsed ? "Expand Session" : "Collapse Session")
            }
        }
        .padding(.horizontal, 4)
        .frame(height: 28)
    }

    // MARK: - Tab Rows (All-Tabs vs Agent-Focus)

    private func tabRow(_ row: IOSTabRow) -> some View {
        let blockID = row.paneID
        let block = model.block(blockID)
        let pane = model.livePanes.paneState(for: blockID)
        let state = IOSActivityState(block: block, pane: pane)
        let kind = IOSProgramKind(block: block)
        let activeSelection = selectedBlockID ?? model.selectedBlock
        let isSelected = style == .ipadSidebar && model.tab(containing: activeSelection) == row.tab
        let isCurrentlyViewed = isSelected && scenePhase == .active
        let halo = style == .iphoneCard
            ? cardBackground
            : (isSelected ? selectedRowFill : canvasBackground)

        return Button {
            if let block {
                unreadTracker.markViewed(block: block)
            }
            onSelectBlock(blockID)
        } label: {
            Group {
                if isAgentFocusActive {
                    agentFocusRowContent(row: row, block: block, kind: kind, state: state, isCurrentlyViewed: isCurrentlyViewed, halo: halo)
                } else {
                    allTabsRowContent(row: row, block: block, kind: kind, state: state, isCurrentlyViewed: isCurrentlyViewed, halo: halo)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .background {
            if isSelected {
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .fill(selectedRowFill)
            }
        }
        .contextMenu {
            Button {
                Task { await model.split(block: blockID, direction: "right") }
            } label: {
                Label("Split Right", systemImage: "rectangle.split.2x1")
            }
            Button {
                Task { await model.split(block: blockID, direction: "down") }
            } label: {
                Label("Split Down", systemImage: "rectangle.split.1x2")
            }
            Button {
                Task { await model.zoom(block: blockID) }
            } label: {
                let zoomed = model.zoomedBlock(inWindowOf: blockID) == blockID
                Label(zoomed ? "Unzoom Pane" : "Zoom Pane",
                      systemImage: zoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right")
            }
            Divider()
            if let block {
                let unread = unreadTracker.hasUnreadAttention(block: block, pane: pane)
                Button {
                    unreadTracker.toggleUnread(block: block)
                } label: {
                    Label(unread ? "Mark as Read" : "Mark as Unread",
                          systemImage: unread ? "envelope.open" : "envelope.badge")
                }
            }
            Button {
                UIPasteboard.general.string = IOSBlockPresentation.koreLink(sessionID: block?.sessionID, blockID: blockID)
            } label: {
                Label("Copy Tab Link", systemImage: "link")
            }
            Button(role: .destructive) {
                Task { await model.closeTab(row.tab) }
            } label: {
                Label("Close Tab", systemImage: "xmark")
            }
        }
    }

    private func allTabsRowContent(
        row: IOSTabRow,
        block: KorePaneInfo?,
        kind: IOSProgramKind,
        state: IOSActivityState?,
        isCurrentlyViewed: Bool,
        halo: Color
    ) -> some View {
        let blockID = row.paneID
        let paneCount = row.paneCount
        let primaryColor = colorScheme == .dark ? Color(koreHex: KorePalette.textPrimaryDark) : Color(koreHex: KorePalette.textPrimaryLight)
        let tertiaryColor = Color(koreHex: KorePalette.textTertiary)
        let title = IOSBlockPresentation.tabTitle(row.tab, model: model)
        let cwd = IOSBlockPresentation.abbreviatedCwd(block)
        let approvalOverride: String? = state == .blocked ? "Waiting for approval" : nil

        let hasUnread = unreadTracker.hasUnreadAttention(
            block: block,
            pane: model.livePanes.paneState(for: blockID),
            isCurrentlyViewed: isCurrentlyViewed
        )

        return HStack(spacing: 12) {
            IOSTabIconView(
                kind: kind,
                paneCount: paneCount,
                size: style == .iphoneCard ? 29 : 26,
                cornerRadius: 7,
                agentFocusStyle: false,
                orientation: .vertical,
                hasUnreadDot: hasUnread,
                haloColor: halo
            )

            Group {
                if let approvalOverride {
                    Text(approvalOverride)
                        .font(.system(size: style == .iphoneCard ? 16 : 14, weight: .medium))
                        .foregroundStyle(primaryColor)
                } else if let cwd {
                    Text("\(Text(title).font(.system(size: style == .iphoneCard ? 16 : 14, weight: .medium)).foregroundStyle(primaryColor)) \(Text(cwd).font(.system(size: style == .iphoneCard ? 15 : 13, weight: .regular)).foregroundStyle(tertiaryColor))")
                } else {
                    Text(title)
                        .font(.system(size: style == .iphoneCard ? 16 : 14, weight: .medium))
                        .foregroundStyle(primaryColor)
                }
            }
            .lineLimit(1)
            .truncationMode(.tail)

            Spacer(minLength: 8)

            if let state, state == .working || state == .blocked || state == .error {
                IOSActivityStatusBadge(state: state)
            }

            if style == .iphoneCard {
                Image(systemName: "chevron.right")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Color(koreHex: colorScheme == .dark ? 0x48484A : 0xC7C7CC))
            }
        }
        .padding(.horizontal, style == .iphoneCard ? 14 : 10)
        .padding(.vertical, style == .iphoneCard ? 10 : 7)
        .frame(minHeight: style == .iphoneCard ? 50 : 40)
    }

    private func agentFocusRowContent(
        row: IOSTabRow,
        block: KorePaneInfo?,
        kind: IOSProgramKind,
        state: IOSActivityState?,
        isCurrentlyViewed: Bool,
        halo: Color
    ) -> some View {
        let primaryColor = colorScheme == .dark ? Color(koreHex: KorePalette.textPrimaryDark) : Color(koreHex: KorePalette.textPrimaryLight)
        let secondaryColor = colorScheme == .dark ? Color(koreHex: KorePalette.textSecondaryDark) : Color(koreHex: KorePalette.textSecondaryLight)
        let tertiaryColor = Color(koreHex: KorePalette.textTertiary)
        let quaternaryColor = Color(koreHex: colorScheme == .dark ? 0x636366 : 0xAEAEB2)
        let blockID = row.paneID
        let title = IOSBlockPresentation.tabTitle(row.tab, model: model)
        let cwd = IOSBlockPresentation.abbreviatedCwd(block)
        let summary = IOSBlockPresentation.taskSummary(block: block, state: state)
        let elapsed: String? = nil

        let hasUnread = unreadTracker.hasUnreadAttention(
            block: block,
            pane: model.livePanes.paneState(for: blockID),
            isCurrentlyViewed: isCurrentlyViewed
        )

        return HStack(spacing: 12) {
            IOSTabIconView(
                kind: kind,
                paneCount: 1,
                size: style == .iphoneCard ? 32 : 28,
                cornerRadius: 8,
                agentFocusStyle: true,
                orientation: .vertical,
                hasUnreadDot: hasUnread,
                haloColor: halo
            )

            VStack(alignment: .leading, spacing: 2) {
                Group {
                    if let cwd {
                        Text("\(Text(title).font(.system(size: style == .iphoneCard ? 16 : 14, weight: .semibold)).foregroundStyle(primaryColor)) \(Text(cwd).font(.system(size: style == .iphoneCard ? 15 : 13, weight: .regular)).foregroundStyle(tertiaryColor))")
                    } else {
                        Text(title)
                            .font(.system(size: style == .iphoneCard ? 16 : 14, weight: .semibold))
                            .foregroundStyle(primaryColor)
                    }
                }
                .lineLimit(1)
                .truncationMode(.tail)

                Text(summary)
                    .font(.system(size: 13, weight: .regular))
                    .foregroundStyle(secondaryColor)
                    .lineLimit(1)
                    .truncationMode(.tail)
            }

            Spacer(minLength: 8)

            VStack(alignment: .trailing, spacing: 3) {
                if let state, state == .working || state == .blocked || state == .error {
                    IOSActivityStatusBadge(state: state)
                } else {
                    Color.clear.frame(width: 1, height: 14)
                }

                if let elapsed {
                    Text(elapsed)
                        .font(.system(size: 12, weight: .regular).monospacedDigit())
                        .foregroundStyle(quaternaryColor)
                }
            }

            if style == .iphoneCard {
                Image(systemName: "chevron.right")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Color(koreHex: colorScheme == .dark ? 0x48484A : 0xC7C7CC))
            }
        }
        .padding(.horizontal, style == .iphoneCard ? 14 : 10)
        .padding(.vertical, style == .iphoneCard ? 10 : 8)
        .frame(minHeight: style == .iphoneCard ? 60 : 52)
    }

    private var selectedRowFill: Color {
        colorScheme == .dark
            ? Color(koreHex: KorePalette.rowSelectedDark)
            : Color(koreHex: KorePalette.rowSelectedLight)
    }

    // MARK: - Search, Filter & Empty States

    private var searchFieldBar: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass")
                .foregroundStyle(Color(koreHex: KorePalette.textTertiary))
            TextField("Search sessions or tabs", text: $searchText)
                .focused($isSearchFieldFocused)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            if !searchText.isEmpty {
                Button { searchText = "" } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(Color(koreHex: KorePalette.textTertiary))
                }
                .buttonStyle(.plain)
            }
        }
        .font(.system(size: 15))
        .padding(.horizontal, 12)
        .frame(height: 38)
        .background(cardBackground, in: Capsule())
    }

    private var activeFilterChip: some View {
        HStack(spacing: 6) {
            Text("Filter: \(statusFilter.rawValue)")
                .font(.system(size: 12, weight: .medium))
            Button { statusFilter = .all } label: {
                Image(systemName: "xmark.circle.fill")
                    .font(.system(size: 13))
            }
            .buttonStyle(.plain)
        }
        .foregroundStyle(Color(koreHex: KorePalette.accent))
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(Color(koreHex: KorePalette.accent).opacity(0.12), in: Capsule())
    }

    private var canRetrySavedHost: Bool {
        !model.connected && (!model.address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || IOSHostStore.shared.hasSavedHost)
    }

    private func errorBanner(_ error: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(.orange)
            VStack(alignment: .leading, spacing: 2) {
                Text(error)
                    .font(.caption)
                    .lineLimit(2)
                if lifecycle.isRetryingLaunchConnect {
                    Text("Retrying connection…")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
            Spacer()
            if canRetrySavedHost {
                Button("Retry") {
                    lifecycle.retryNow()
                }
                .font(.caption.weight(.semibold))
                .buttonStyle(.borderedProminent)
                .controlSize(.mini)
                .tint(Color(koreHex: KorePalette.ctaFill))
                .disabled(model.busy)
            }
            Button { model.error = nil } label: {
                Image(systemName: "xmark")
                    .font(.caption.weight(.semibold))
            }
            .buttonStyle(.plain)
        }
        .padding(10)
        .background(.orange.opacity(0.14), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private var disconnectedState: some View {
        VStack(spacing: 16) {
            Image(systemName: "server.rack")
                .font(.system(size: 38, weight: .light))
                .foregroundStyle(Color(koreHex: KorePalette.textTertiary))
            Text(lifecycle.isRetryingLaunchConnect ? "Reconnecting to Remote Host…" : "No Remote Host Connected")
                .font(.system(size: 17, weight: .semibold))
            Text("Connect to a Kore server to browse live sessions and panes.")
                .font(.system(size: 14))
                .foregroundStyle(Color(koreHex: KorePalette.textTertiary))
                .multilineTextAlignment(.center)
            HStack(spacing: 10) {
                if canRetrySavedHost {
                    Button(model.busy ? "Connecting…" : "Retry") {
                        lifecycle.retryNow()
                    }
                    .koreGlassButton()
                    .disabled(model.busy)
                }
                Button("Connect to Remote Host") { onOpenConnect() }
                    .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 64)
        .padding(.horizontal, 24)
    }

    private var emptyState: some View {
        VStack(spacing: 12) {
            Image(systemName: isAgentFocusActive ? "eye" : "terminal")
                .font(.system(size: 32, weight: .light))
                .foregroundStyle(Color(koreHex: KorePalette.textTertiary))
            Text(searchText.isEmpty ? "No Sessions" : "No Matching Tabs")
                .font(.system(size: 16, weight: .semibold))
            if !searchText.isEmpty || statusFilter != .all {
                Button("Clear Filters") {
                    searchText = ""
                    statusFilter = .all
                }
                .koreGlassButton()
            } else {
                Button("New Session") {
                    Task { await model.newSession() }
                }
                .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 56)
    }
}
#endif
