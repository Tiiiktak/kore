#if os(macOS)
import KoreDesign
import SwiftUI

/// Direction of Settings navigation for subtle directional slide+fade transitions.
enum KoreSettingsNavDirection: Sendable {
    case forward
    case backward
    case direct
}

/// Observable navigation and search state shared between the window controller
/// and the SwiftUI Settings hierarchy.
@MainActor
final class KoreSettingsViewModel: ObservableObject {
    @Published var history: KoreSettingsNavigationHistory
    @Published var searchQuery: String = ""
    @Published var showingSearchResults: Bool = false
    @Published var spotlightID: String?
    @Published var editingShortcutActionID: String?
    @Published var lastDirection: KoreSettingsNavDirection = .direct

    init(initialTab: KoreSettingsTab = .general) {
        self.history = KoreSettingsNavigationHistory(initial: initialTab)
    }

    var selectedTab: KoreSettingsTab { history.current }
    var canGoBack: Bool { history.canGoBack }
    var canGoForward: Bool { history.canGoForward }

    var trimmedQuery: String {
        searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    var isSearching: Bool {
        !trimmedQuery.isEmpty
    }

    func selectTab(_ tab: KoreSettingsTab) {
        showingSearchResults = false
        lastDirection = .direct
        history.navigate(to: tab)
    }

    func goBack() {
        guard history.canGoBack else { return }
        showingSearchResults = false
        lastDirection = .backward
        _ = history.goBack()
    }

    func goForward() {
        guard history.canGoForward else { return }
        showingSearchResults = false
        lastDirection = .forward
        _ = history.goForward()
    }

    func updateSearch(_ query: String) {
        searchQuery = query
        showingSearchResults = !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    func reveal(id: String, in tab: KoreSettingsTab) {
        showingSearchResults = false
        lastDirection = .forward
        history.navigate(to: tab)
        spotlightID = id
    }
}

/// Root view of the macOS Settings window crafted to Rex-caliber Apple HIG standards:
/// - Left sidebar with Search capsule cleanly below traffic lights (zero dead 38pt gap)
/// - Prominent Kore Server live status row at top
/// - 9 colorful macOS 22×22 icon-badge tabs with hover highlight & `matchedGeometryEffect` selection pill
/// - Single-row right header with `< | >` Glass Back/Forward pill + bold localized title
/// - Directional slide+fade transitions & live bilingual (`zh-Hans` / `en`) zero-restart localization
struct KoreSettingsRootView: View {
    @ObservedObject var store: KoreSettingsStore
    @ObservedObject var viewModel: KoreSettingsViewModel
    @ObservedObject private var lang = SettingsLanguageStore.shared
    @ObservedObject private var modelBridge = KoreSettingsModelBridge.shared
    @ObservedObject private var actions = WorkspaceActions.shared

    @Namespace private var sidebarNamespace
    @Environment(\.colorScheme) private var systemColorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @State private var hoveredTab: KoreSettingsTab?
    @State private var hoveredServerRow = false
    @State private var hoveredSearchResultRow = false
    @State private var hoveredBack = false
    @State private var hoveredForward = false
    @FocusState private var searchFocused: Bool

    /// Rex sidebar order grouped into 4 visual clusters matching screenshots 5–8.
    private static let sidebarGroups: [[KoreSettingsTab]] = [
        [.general, .remoteHosts],
        [.interface, .themes],
        [.terminal, .shortcuts, .integrations, .notifications],
        [.developer],
    ]

    private var appearanceStyle: KoreAppearanceStyle {
        store.choice(forKey: "interface.appearance.style") == "classic" ? .classic : .glass
    }

    private var preferredScheme: ColorScheme? {
        switch store.choice(forKey: "interface.appearance.scheme") {
        case "light": return .light
        case "dark": return .dark
        default: return nil
        }
    }

    private var effectiveColorScheme: ColorScheme {
        preferredScheme ?? systemColorScheme
    }

    private var activeTheme: KoreTheme {
        effectiveColorScheme == .dark ? .koreDark : .merinoLight
    }

    private var tintWithTheme: Bool {
        store.bool(forKey: "interface.appearance.tint")
    }

    private var model: WorkspaceModel? {
        modelBridge.model ?? actions.model
    }

    var body: some View {
        HStack(spacing: 0) {
            sidebar
                .frame(width: 226)
            Rectangle()
                .fill(effectiveColorScheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.07))
                .frame(width: 0.75)
                .ignoresSafeArea(.container, edges: .top)
            detailPane
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .ignoresSafeArea(.container, edges: .top)
        .environment(\.koreAppearanceStyle, appearanceStyle)
        .environment(\.koreTheme, activeTheme)
        .environment(\.locale, lang.effectiveLocale)
        .preferredColorScheme(preferredScheme)
        .frame(minWidth: 720, minHeight: 500)
        .onAppear {
            modelBridge.attachIfNeeded()
        }
    }

    // MARK: - Left Sidebar (Rex Screenshots 5–8)

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 0) {
            // Exact clearance below macOS traffic lights (y = 18..34pt → 42pt starts cleanly at +8pt)
            Spacer()
                .frame(height: 42)

            // Search Settings Capsule directly below traffic lights
            searchFieldCapsule
                .padding(.horizontal, 12)
                .padding(.bottom, 10)

            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    // Prominent Kore Server live status row
                    serverStatusRow
                        .padding(.bottom, 10)

                    if viewModel.isSearching {
                        let totalMatches = totalSearchMatchCount(for: viewModel.trimmedQuery)
                        searchResultsSidebarRow(matchCount: totalMatches)
                        Rectangle()
                            .fill(effectiveColorScheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.07))
                            .frame(height: 0.5)
                            .padding(.vertical, 6)
                            .padding(.horizontal, 8)
                    }

                    ForEach(Array(Self.sidebarGroups.enumerated()), id: \.offset) { groupIdx, group in
                        if groupIdx > 0 {
                            Spacer()
                                .frame(height: 12)
                        }
                        ForEach(group) { tab in
                            let matchCount = viewModel.isSearching
                                ? searchMatchCount(in: tab, query: viewModel.trimmedQuery)
                                : 0
                            sidebarTabRow(
                                tab: tab,
                                isSelected: !viewModel.showingSearchResults && viewModel.selectedTab == tab,
                                badgeCount: viewModel.isSearching && matchCount > 0 ? matchCount : nil
                            )
                        }
                    }
                }
                .padding(.horizontal, 10)
                .padding(.top, 2)
                .padding(.bottom, 16)
            }
            .koreScrollEdgeSoft([.top, .bottom])
        }
        .background(
            KoreSidebarBackdrop(tintTheme: tintWithTheme)
                .ignoresSafeArea()
        )
        .environment(\.koreInsideGlassSurface, true)
    }

    private var searchFieldCapsule: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 12.5, weight: .medium))
                .foregroundStyle(.secondary)

            TextField(
                SettingsL10n.tr("settings.search.placeholder"),
                text: Binding(
                    get: { viewModel.searchQuery },
                    set: { viewModel.updateSearch($0) }
                )
            )
            .textFieldStyle(.plain)
            .font(.system(size: 13))
            .focused($searchFocused)

            if viewModel.isSearching {
                Button {
                    viewModel.updateSearch("")
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(SettingsL10n.tr("settings.search.clear"))
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 28)
        .background(
            Capsule()
                .fill(effectiveColorScheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.055))
        )
        .overlay(
            Capsule()
                .strokeBorder(
                    searchFocused
                        ? Color.accentColor.opacity(0.60)
                        : (effectiveColorScheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.05)),
                    lineWidth: searchFocused ? 1.2 : 0.5
                )
        )
    }

    private var serverStatusRow: some View {
        let isConnected = model?.connected == true
        let isConnecting = model?.connectingHostID != nil
        let statusText: String = {
            if isConnecting { return SettingsL10n.tr("settings.server.connecting") }
            if isConnected { return SettingsL10n.tr("settings.server.running") }
            return SettingsL10n.tr("settings.server.disconnected")
        }()
        let statusDotColor: Color = isConnected ? Color(red: 0.16, green: 0.80, blue: 0.36) : (isConnecting ? .orange : .secondary.opacity(0.55))

        return Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.24)) {
                viewModel.selectTab(.remoteHosts)
            }
        } label: {
            HStack(spacing: 10) {
                ZStack {
                    Circle()
                        .fill(
                            LinearGradient(
                                colors: [
                                    Color(red: 0.96, green: 0.45, blue: 0.30),
                                    Color(red: 0.82, green: 0.32, blue: 0.24),
                                ],
                                startPoint: .topLeading,
                                endPoint: .bottomTrailing
                            )
                        )
                        .frame(width: 32, height: 32)
                    SettingsTransparentBrandGlyph(size: 18, tint: .white)
                }
                .shadow(color: Color.black.opacity(0.14), radius: 2, y: 1)

                VStack(alignment: .leading, spacing: 1.5) {
                    Text(SettingsL10n.tr("settings.server.title"))
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    HStack(spacing: 4) {
                        Circle()
                            .fill(statusDotColor)
                            .frame(width: 6, height: 6)
                        Text(statusText)
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .background(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(
                        hoveredServerRow
                            ? (effectiveColorScheme == .dark ? Color.white.opacity(0.07) : Color.black.opacity(0.045))
                            : Color.clear
                    )
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.98))
        .onHover { hovering in
            withAnimation(.easeOut(duration: 0.12)) { hoveredServerRow = hovering }
        }
        .help(SettingsL10n.tr("settings.server.hint"))
    }

    private func searchResultsSidebarRow(matchCount: Int) -> some View {
        let isSelected = viewModel.showingSearchResults
        return Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.22)) {
                viewModel.showingSearchResults = true
            }
        } label: {
            HStack(spacing: 9) {
                ZStack {
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .fill(Color.accentColor)
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.white)
                }
                .frame(width: 22, height: 22)

                Text(SettingsL10n.tr("settings.search.results"))
                    .font(.system(size: 13, weight: isSelected ? .semibold : .regular))
                    .foregroundStyle(.primary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                SettingsNumericText(
                    text: "\(matchCount)",
                    value: Double(matchCount),
                    font: .caption2.monospacedDigit().weight(.medium),
                    color: .secondary
                )
                .padding(.horizontal, 6)
                .padding(.vertical, 1)
                .background(Capsule().fill(Color.primary.opacity(0.08)))
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5.5)
            .background {
                if isSelected {
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .fill(selectedRowFill)
                        .matchedGeometryEffect(id: "settings-sidebar-pill", in: sidebarNamespace)
                } else if hoveredSearchResultRow {
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .fill(hoverRowFill)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.98))
        .onHover { hoveredSearchResultRow = $0 }
    }

    private func sidebarTabRow(
        tab: KoreSettingsTab,
        isSelected: Bool,
        badgeCount: Int?
    ) -> some View {
        let isHovered = hoveredTab == tab && !isSelected
        return Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.24, extraBounce: 0.04)) {
                viewModel.selectTab(tab)
            }
        } label: {
            HStack(spacing: 9) {
                SettingsSidebarIconBadge(tab: tab)

                Text(SettingsL10n.tabTitle(tab))
                    .font(.system(size: 13, weight: isSelected ? .semibold : .regular))
                    .foregroundStyle(.primary)
                    .lineLimit(1)

                Spacer(minLength: 4)

                if let badgeCount {
                    SettingsNumericText(
                        text: "\(badgeCount)",
                        value: Double(badgeCount),
                        font: .caption2.monospacedDigit().weight(.medium),
                        color: .secondary
                    )
                    .padding(.horizontal, 6)
                    .padding(.vertical, 1)
                    .background(Capsule().fill(Color.primary.opacity(0.08)))
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5.5)
            .background {
                if isSelected {
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .fill(selectedRowFill)
                        .matchedGeometryEffect(id: "settings-sidebar-pill", in: sidebarNamespace)
                } else if isHovered {
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .fill(hoverRowFill)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.98))
        .onHover { hovering in
            withAnimation(.easeOut(duration: 0.12)) {
                hoveredTab = hovering ? tab : (hoveredTab == tab ? nil : hoveredTab)
            }
        }
    }

    private var selectedRowFill: Color {
        effectiveColorScheme == .dark ? Color.white.opacity(0.11) : Color.black.opacity(0.065)
    }

    private var hoverRowFill: Color {
        effectiveColorScheme == .dark ? Color.white.opacity(0.055) : Color.black.opacity(0.035)
    }

    // MARK: - Right Detail Pane

    private var detailPane: some View {
        VStack(spacing: 0) {
            detailHeader
            if viewModel.showingSearchResults && viewModel.isSearching {
                searchResultsView
            } else {
                tabDetailScrollView(for: viewModel.selectedTab)
                    .id("\(viewModel.selectedTab.rawValue)-\(lang.resolvedLanguageCode)")
                    .transition(detailTransition)
            }
        }
        .background(detailCanvasBackground)
        .animation(reduceMotion ? nil : .snappy(duration: 0.24, extraBounce: 0.02), value: viewModel.selectedTab)
    }

    private var detailTransition: AnyTransition {
        guard !reduceMotion else { return .opacity }
        switch viewModel.lastDirection {
        case .backward:
            return .asymmetric(
                insertion: .move(edge: .leading).combined(with: .opacity),
                removal: .move(edge: .trailing).combined(with: .opacity)
            )
        case .forward:
            return .asymmetric(
                insertion: .move(edge: .trailing).combined(with: .opacity),
                removal: .move(edge: .leading).combined(with: .opacity)
            )
        case .direct:
            return .opacity
        }
    }

    private var detailCanvasBackground: Color {
        effectiveColorScheme == .dark ? Color(red: 0.11, green: 0.115, blue: 0.13) : Color.white
    }

    /// Single compact Rex-style top bar aligned with macOS traffic lights:
    /// `< | >` Glass Back/Forward pill + bold section title + optional Reset Defaults button.
    private var detailHeader: some View {
        let showingResults = viewModel.showingSearchResults && viewModel.isSearching
        let tab = viewModel.selectedTab
        let tabSettings = KoreSettingsSchema.settings(in: tab)
        let hasModifiedInTab = !showingResults && tabSettings.contains { store.isModified(key: $0.key) }

        return HStack(spacing: 14) {
            backForwardGlassPill

            Text(showingResults ? SettingsL10n.tr("settings.search.results") : SettingsL10n.tabTitle(tab))
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(.primary)
                .lineLimit(1)
                .contentTransition(.opacity)

            Spacer(minLength: 8)

            if hasModifiedInTab {
                Button(SettingsL10n.tr("settings.reset.tab")) {
                    withAnimation(reduceMotion ? nil : .snappy(duration: 0.2)) {
                        for descriptor in tabSettings {
                            store.reset(key: descriptor.key)
                        }
                    }
                }
                .controlSize(.small)
                .buttonStyle(SettingsPressButtonStyle())
            }
        }
        .padding(.horizontal, 18)
        .padding(.top, 12)
        .padding(.bottom, 10)
        .frame(height: 54)
    }

    private var backForwardGlassPill: some View {
        HStack(spacing: 0) {
            Button {
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.24)) {
                    viewModel.goBack()
                }
            } label: {
                Image(systemName: "chevron.left")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(viewModel.canGoBack ? Color.primary : Color.secondary.opacity(0.38))
                    .frame(width: 32, height: 28)
                    .background(
                        hoveredBack && viewModel.canGoBack
                            ? (effectiveColorScheme == .dark ? Color.white.opacity(0.09) : Color.black.opacity(0.05))
                            : Color.clear
                    )
                    .contentShape(Rectangle())
            }
            .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.94))
            .disabled(!viewModel.canGoBack)
            .keyboardShortcut("[", modifiers: .command)
            .onHover { hoveredBack = $0 }
            .help(SettingsL10n.tr("settings.nav.back"))
            .accessibilityLabel(SettingsL10n.tr("settings.nav.back"))

            Rectangle()
                .fill(effectiveColorScheme == .dark ? Color.white.opacity(0.12) : Color.black.opacity(0.09))
                .frame(width: 0.75, height: 15)

            Button {
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.24)) {
                    viewModel.goForward()
                }
            } label: {
                Image(systemName: "chevron.right")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(viewModel.canGoForward ? Color.primary : Color.secondary.opacity(0.38))
                    .frame(width: 32, height: 28)
                    .background(
                        hoveredForward && viewModel.canGoForward
                            ? (effectiveColorScheme == .dark ? Color.white.opacity(0.09) : Color.black.opacity(0.05))
                            : Color.clear
                    )
                    .contentShape(Rectangle())
            }
            .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.94))
            .disabled(!viewModel.canGoForward)
            .keyboardShortcut("]", modifiers: .command)
            .onHover { hoveredForward = $0 }
            .help(SettingsL10n.tr("settings.nav.forward"))
            .accessibilityLabel(SettingsL10n.tr("settings.nav.forward"))
        }
        .clipShape(Capsule())
        .koreGlassSurface(.regular, in: Capsule())
        .overlay(
            Capsule()
                .strokeBorder(effectiveColorScheme == .dark ? Color.white.opacity(0.12) : Color.black.opacity(0.08), lineWidth: 0.5)
        )
        .shadow(color: Color.black.opacity(effectiveColorScheme == .dark ? 0.22 : 0.06), radius: 3, y: 1)
    }

    // MARK: - Tab Detail Scroll View

    private func tabDetailScrollView(for tab: KoreSettingsTab) -> some View {
        let query = viewModel.trimmedQuery

        return ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    switch tab {
                    case .general:
                        KoreSettingsGeneralView(store: store, highlightQuery: query, spotlightID: viewModel.spotlightID)
                    case .remoteHosts:
                        if let model {
                            KoreUnifiedHostsView(
                                model: model,
                                settingsStore: store,
                                initialTab: .hosts,
                                embeddedInSettings: true,
                                spotlightID: viewModel.spotlightID
                            )
                        } else {
                            SettingsGroupedCard {
                                Text(SettingsL10n.tr("hosts.status.disconnected_hint"))
                                    .font(.system(size: 12.5))
                                    .foregroundStyle(.secondary)
                            }
                        }
                    case .interface:
                        KoreSettingsInterfaceView(store: store, highlightQuery: query, spotlightID: viewModel.spotlightID)
                    case .themes:
                        ThemesGallerySettingsSection(store: store, highlightQuery: query, spotlightID: viewModel.spotlightID)
                    case .terminal:
                        KoreSettingsTerminalView(store: store, highlightQuery: query, spotlightID: viewModel.spotlightID)
                    case .shortcuts:
                        ShortcutsSettingsSection(spotlightActionID: $viewModel.editingShortcutActionID)
                    case .integrations:
                        KoreSettingsIntegrationsView(highlightQuery: query, spotlightID: viewModel.spotlightID)
                    case .notifications:
                        KoreSettingsNotificationsView(store: store, highlightQuery: query, spotlightID: viewModel.spotlightID)
                    case .developer:
                        KoreSettingsDeveloperView(store: store, highlightQuery: query, spotlightID: viewModel.spotlightID)
                    }
                }
                .padding(.horizontal, 20)
                .padding(.top, 6)
                .padding(.bottom, 26)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .koreScrollEdgeSoft(.top)
            .onChange(of: viewModel.spotlightID) { _, target in
                guard let target else { return }
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.25)) {
                    proxy.scrollTo(target, anchor: .center)
                }
            }
        }
    }

    // MARK: - Bilingual Search Results View

    private var searchResultsView: some View {
        let query = viewModel.trimmedQuery
        let settingMatches = SettingsL10n.search(query)
        let liveSectionMatches = KoreSettingsLiveSectionIndex.search(query)

        return Group {
            if settingMatches.isEmpty && liveSectionMatches.isEmpty {
                ContentUnavailableView(
                    SettingsL10n.tr("settings.search.empty.title"),
                    systemImage: "magnifyingglass",
                    description: Text(SettingsL10n.tr("settings.search.empty.desc", query))
                )
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 18) {
                        ForEach(Self.sidebarGroups.flatMap { $0 }) { tab in
                            let tabSettings = settingMatches.filter { $0.tab == tab }
                            let tabLiveSections = liveSectionMatches.filter { $0.tab == tab }
                            if !tabSettings.isEmpty || !tabLiveSections.isEmpty {
                                VStack(alignment: .leading, spacing: 8) {
                                    HStack(spacing: 8) {
                                        SettingsSidebarIconBadge(tab: tab)
                                        Text(SettingsL10n.tabTitle(tab))
                                            .font(.system(size: 13.5, weight: .semibold))
                                    }
                                    .padding(.horizontal, 4)

                                    SettingsGroupedCard {
                                        ForEach(Array(tabSettings.enumerated()), id: \.element.id) { idx, descriptor in
                                            if idx > 0 { SettingsCardDivider() }
                                            VStack(alignment: .leading, spacing: 4) {
                                                HStack {
                                                    Text(SettingsL10n.groupTitle(tab: descriptor.tab, group: descriptor.group))
                                                        .font(.caption2)
                                                        .foregroundStyle(.secondary)
                                                    Spacer()
                                                    Button(SettingsL10n.tr("settings.search.show_in", SettingsL10n.tabTitle(tab))) {
                                                        viewModel.reveal(id: descriptor.key, in: tab)
                                                    }
                                                    .buttonStyle(.link)
                                                    .font(.caption)
                                                }
                                                KoreSettingRowView(
                                                    descriptor: descriptor,
                                                    store: store,
                                                    highlightQuery: query,
                                                    isSpotlighted: false
                                                )
                                            }
                                        }

                                        ForEach(Array(tabLiveSections.enumerated()), id: \.element.id) { idx, entry in
                                            if idx > 0 || !tabSettings.isEmpty { SettingsCardDivider() }
                                            HStack(spacing: 10) {
                                                Image(systemName: entry.systemImage)
                                                    .foregroundStyle(Color.accentColor)
                                                    .frame(width: 18)
                                                VStack(alignment: .leading, spacing: 2) {
                                                    Text(koreHighlightedText(SettingsL10n.tr(entry.titleKey), query: query))
                                                        .font(.system(size: 13))
                                                    Text(koreHighlightedText(SettingsL10n.tr(entry.descKey), query: query))
                                                        .font(.system(size: 11.5))
                                                        .foregroundStyle(.secondary)
                                                }
                                                Spacer()
                                                Button(SettingsL10n.tr("settings.search.open_in", SettingsL10n.tabTitle(tab))) {
                                                    viewModel.reveal(id: entry.id, in: tab)
                                                }
                                                .buttonStyle(.link)
                                                .font(.caption)
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    .padding(.horizontal, 20)
                    .padding(.top, 6)
                    .padding(.bottom, 26)
                }
                .koreScrollEdgeSoft(.top)
            }
        }
    }

    private func searchMatchCount(in tab: KoreSettingsTab, query: String) -> Int {
        let settingsCount = SettingsL10n.search(query).filter { $0.tab == tab }.count
        let liveCount = KoreSettingsLiveSectionIndex.search(query).filter { $0.tab == tab }.count
        return settingsCount + liveCount
    }

    private func totalSearchMatchCount(for query: String) -> Int {
        SettingsL10n.search(query).count + KoreSettingsLiveSectionIndex.search(query).count
    }
}

/// Bilingual search index for live custom SwiftUI Settings sections across all 9 tabs.
private struct KoreSettingsLiveSectionEntry: Identifiable {
    let id: String
    let tab: KoreSettingsTab
    let titleKey: String
    let descKey: String
    let keywords: String
    let systemImage: String
}

@MainActor
private enum KoreSettingsLiveSectionIndex {
    static let all: [KoreSettingsLiveSectionEntry] = [
        KoreSettingsLiveSectionEntry(id: "general.startup.login", tab: .general, titleKey: "live.general.startup.title", descKey: "live.general.startup.desc", keywords: "startup login launch boot 登录 启动 开机", systemImage: "power"),
        KoreSettingsLiveSectionEntry(id: "general.language", tab: .general, titleKey: "live.general.language.title", descKey: "live.general.language.desc", keywords: "language locale i18n chinese english 语言 中文 英文 简体中文", systemImage: "globe"),
        KoreSettingsLiveSectionEntry(id: "general.identity.device_label", tab: .general, titleKey: "live.general.identity.title", descKey: "live.general.identity.desc", keywords: "identity name client label 设备 名称 标识", systemImage: "laptopcomputer"),
        KoreSettingsLiveSectionEntry(id: "general.about.version", tab: .general, titleKey: "live.general.about.title", descKey: "live.general.about.desc", keywords: "about version update stable beta copy 版本 更新 通道", systemImage: "info.circle"),
        KoreSettingsLiveSectionEntry(id: "terminal.trusted_links.list", tab: .terminal, titleKey: "live.terminal.trusted_links.title", descKey: "live.terminal.trusted_links.desc", keywords: "links urls schemes osc8 链接 协议 白名单", systemImage: "link"),
        KoreSettingsLiveSectionEntry(id: "notifications.test", tab: .notifications, titleKey: "live.notifications.test.title", descKey: "live.notifications.test.desc", keywords: "test notification banner webhook sound 测试 通知 提示音", systemImage: "bell.badge"),
        KoreSettingsLiveSectionEntry(id: "remote.server.status", tab: .remoteHosts, titleKey: "live.remote.hosts.title", descKey: "live.remote.hosts.desc", keywords: "server host node ssh mosh relay pair qr tailscale tls 服务器 主机 节点 配对 中继", systemImage: "server.rack"),
        KoreSettingsLiveSectionEntry(id: "remote.tunnels", tab: .remoteHosts, titleKey: "live.remote.tunnels.title", descKey: "live.remote.tunnels.desc", keywords: "tunnel port forward tcp listen 端口 转发 隧道", systemImage: "arrow.left.arrow.right"),
        KoreSettingsLiveSectionEntry(id: "integrations.agents.install", tab: .integrations, titleKey: "live.integrations.agents.title", descKey: "live.integrations.agents.desc", keywords: "claude codex gemini skill hooks acp agent 集成 技能", systemImage: "cpu"),
        KoreSettingsLiveSectionEntry(id: "integrations.permissions.privacy", tab: .integrations, titleKey: "live.integrations.privacy.title", descKey: "live.integrations.privacy.desc", keywords: "privacy accessibility screen recording ssh camera permissions 隐私 权限 辅助功能 屏幕录制", systemImage: "hand.raised"),
        KoreSettingsLiveSectionEntry(id: "developer.diagnostics.tools", tab: .developer, titleKey: "live.developer.diagnostics.title", descKey: "live.developer.diagnostics.desc", keywords: "telemetry ws rtt seq debug report kore.toml reset reconnect 遥测 诊断 延迟 调试", systemImage: "wrench.and.screwdriver"),
    ]

    static func search(_ query: String) -> [KoreSettingsLiveSectionEntry] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return [] }
        let terms = trimmed.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
        let store = SettingsLanguageStore.shared
        return all.filter { entry in
            let titleBoth = store.localizedBothLanguages(entry.titleKey)
            let descBoth = store.localizedBothLanguages(entry.descKey)
            let tabBoth = store.localizedBothLanguages("settings.tab.\(entry.tab.rawValue)")
            let haystack = "\(tabBoth.zh) \(tabBoth.en) \(titleBoth.zh) \(titleBoth.en) \(descBoth.zh) \(descBoth.en) \(entry.keywords)".lowercased()
            return terms.allSatisfy { haystack.contains($0) }
        }
    }
}
#endif
