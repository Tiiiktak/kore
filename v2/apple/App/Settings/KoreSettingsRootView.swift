#if os(macOS)
import KoreDesign
import SwiftUI

/// Observable navigation and search state shared between the window controller
/// and the SwiftUI Settings hierarchy.
@MainActor
final class KoreSettingsViewModel: ObservableObject {
    @Published var history: KoreSettingsNavigationHistory
    @Published var searchQuery: String = ""
    @Published var showingSearchResults: Bool = false
    @Published var spotlightID: String?
    /// Set by Command Palette (`⌘↩`) to jump directly into recording an action's shortcut.
    @Published var editingShortcutActionID: String?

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
        history.navigate(to: tab)
    }

    func goBack() {
        showingSearchResults = false
        _ = history.goBack()
    }

    func goForward() {
        showingSearchResults = false
        _ = history.goForward()
    }

    func updateSearch(_ query: String) {
        searchQuery = query
        showingSearchResults = !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    func reveal(id: String, in tab: KoreSettingsTab) {
        showingSearchResults = false
        history.navigate(to: tab)
        spotlightID = id
    }
}

/// Root view of the macOS Settings window: left category sidebar (Glass on macOS 26+,
/// NSVisualEffectView `.sidebar` on macOS 15) + live search + Back/Forward history +
/// grouped Form detail pane.
struct KoreSettingsRootView: View {
    @ObservedObject var store: KoreSettingsStore
    @ObservedObject var viewModel: KoreSettingsViewModel
    @Environment(\.colorScheme) private var systemColorScheme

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

    private var activeTheme: KoreTheme {
        let isDark = (preferredScheme ?? systemColorScheme) == .dark
        return isDark ? .koreDark : .merinoLight
    }

    private var tintWithTheme: Bool {
        store.bool(forKey: "interface.appearance.tint")
    }

    var body: some View {
        HStack(spacing: 0) {
            sidebar
                .frame(width: 232)
            Divider()
            detailPane
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .toolbar {
            settingsToolbar
        }
        .environment(\.koreAppearanceStyle, appearanceStyle)
        .environment(\.koreTheme, activeTheme)
        .preferredColorScheme(preferredScheme)
        .frame(minWidth: 720, minHeight: 500)
    }

    @ToolbarContentBuilder
    private var settingsToolbar: some ToolbarContent {
        ToolbarItemGroup(placement: .navigation) {
            Button {
                viewModel.goBack()
            } label: {
                Image(systemName: "chevron.left")
            }
            .disabled(!viewModel.canGoBack)
            .keyboardShortcut("[", modifiers: .command)
            .help("Back")
            .accessibilityLabel("Back")

            Button {
                viewModel.goForward()
            } label: {
                Image(systemName: "chevron.right")
            }
            .disabled(!viewModel.canGoForward)
            .keyboardShortcut("]", modifiers: .command)
            .help("Forward")
            .accessibilityLabel("Forward")
        }

        if #available(macOS 26.0, *) {
            ToolbarSpacer(.flexible)
        }

        ToolbarItem(placement: .primaryAction) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                    .font(.callout)
                TextField("Search Settings", text: Binding(
                    get: { viewModel.searchQuery },
                    set: { viewModel.updateSearch($0) }
                ))
                .textFieldStyle(.plain)
                .frame(width: 180)
                if viewModel.isSearching {
                    Button {
                        viewModel.updateSearch("")
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.borderless)
                    .accessibilityLabel("Clear Search")
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
        }
    }

    // MARK: - Sidebar

    private var sidebar: some View {
        VStack(spacing: 8) {
            // Category list.
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    if viewModel.isSearching {
                        let totalMatches = totalSearchMatchCount(for: viewModel.trimmedQuery)
                        sidebarRow(
                            title: "Search Results",
                            systemImage: "magnifyingglass",
                            isSelected: viewModel.showingSearchResults,
                            badgeCount: totalMatches
                        ) {
                            viewModel.showingSearchResults = true
                        }
                        Divider()
                            .padding(.vertical, 6)
                            .padding(.horizontal, 8)
                    }

                    ForEach(KoreSettingsTab.allCases) { tab in
                        let matchCount = viewModel.isSearching
                            ? searchMatchCount(in: tab, query: viewModel.trimmedQuery)
                            : 0
                        sidebarRow(
                            title: tab.title,
                            systemImage: tab.systemImage,
                            isSelected: !viewModel.showingSearchResults && viewModel.selectedTab == tab,
                            badgeCount: viewModel.isSearching && matchCount > 0 ? matchCount : nil
                        ) {
                            viewModel.selectTab(tab)
                        }
                    }
                }
                .padding(.horizontal, 10)
                .padding(.top, 10)
                .padding(.bottom, 12)
            }
            .koreScrollEdgeSoft([.top, .bottom])
        }
        .padding(.top, 38)
        .background(
            KoreSidebarBackdrop(tintTheme: tintWithTheme)
                .ignoresSafeArea()
        )
        // Everything inside the sidebar sits on a Kore surface; prevent glass-over-glass.
        .environment(\.koreInsideGlassSurface, true)
    }

    private func sidebarRow(
        title: String,
        systemImage: String,
        isSelected: Bool,
        badgeCount: Int?,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: systemImage)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(isSelected ? Color.accentColor : Color.secondary)
                    .frame(width: 18)
                Text(title)
                    .font(.system(size: 13, weight: isSelected ? .semibold : .regular))
                    .foregroundStyle(.primary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if let badgeCount {
                    Text("\(badgeCount)")
                        .font(.caption2.monospacedDigit().weight(.medium))
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 1)
                        .background(Capsule().fill(Color.primary.opacity(0.08)))
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(isSelected ? activeTheme.rowSelectedBackground : Color.clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    // MARK: - Detail Pane

    private var detailPane: some View {
        VStack(spacing: 0) {
            detailHeader
            Divider()
            if viewModel.showingSearchResults && viewModel.isSearching {
                searchResultsView
            } else {
                tabFormView(for: viewModel.selectedTab)
            }
        }
    }

    private var detailHeader: some View {
        let showingResults = viewModel.showingSearchResults && viewModel.isSearching
        let tab = viewModel.selectedTab
        let tabSettings = KoreSettingsSchema.settings(in: tab)
        let hasModifiedInTab = !showingResults && tabSettings.contains { store.isModified(key: $0.key) }

        return HStack(spacing: 10) {
            Image(systemName: showingResults ? "magnifyingglass" : tab.systemImage)
                .font(.title3)
                .foregroundStyle(.secondary)
            Text(showingResults ? "Search Results" : tab.title)
                .font(.title3.weight(.semibold))
            Spacer()
            if hasModifiedInTab {
                Button("Reset Tab to Defaults") {
                    for descriptor in tabSettings {
                        store.reset(key: descriptor.key)
                    }
                }
                .controlSize(.small)
            }
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 12)
    }

    private func tabFormView(for tab: KoreSettingsTab) -> some View {
        let groups = KoreSettingsSchema.groups(in: tab)
        let placeholders = KoreSettingsPlaceholderCatalog.sections(in: tab)
        let query = viewModel.trimmedQuery

        return ScrollViewReader { proxy in
            Form {
                if tab == .remoteHosts {
                    RemoteHostsSettingsSection()
                }
                if tab == .shortcuts {
                    ShortcutsSettingsSection(spotlightActionID: $viewModel.editingShortcutActionID)
                }
                if tab == .themes {
                    ThemesGallerySettingsSection()
                }

                ForEach(groups) { group in
                    Section(group.title) {
                        ForEach(group.settings) { descriptor in
                            KoreSettingRowView(
                                descriptor: descriptor,
                                store: store,
                                highlightQuery: query,
                                isSpotlighted: viewModel.spotlightID == descriptor.key
                            )
                            .id(descriptor.key)
                        }
                    }
                }

                if tab == .interface {
                    AdvancedAppearanceSettingsSection()
                }

                ForEach(placeholders) { section in
                    Section(section.title) {
                        ForEach(section.rows) { row in
                            KoreSettingsPlaceholderRowView(
                                row: row,
                                highlightQuery: query,
                                isSpotlighted: viewModel.spotlightID == row.id
                            )
                            .id(row.id)
                        }
                    }
                }
            }
            .formStyle(.grouped)
            .koreScrollEdgeSoft(.top)
            .onChange(of: viewModel.spotlightID) { _, target in
                guard let target else { return }
                withAnimation {
                    proxy.scrollTo(target, anchor: .center)
                }
            }
        }
    }

    private var searchResultsView: some View {
        let query = viewModel.trimmedQuery
        let settingMatches = KoreSettingsSchema.search(query)
        let placeholderMatches = KoreSettingsPlaceholderCatalog.search(query)

        return Group {
            if settingMatches.isEmpty && placeholderMatches.isEmpty {
                ContentUnavailableView(
                    "No Results",
                    systemImage: "magnifyingglass",
                    description: Text("No settings match \"\(query)\".")
                )
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                Form {
                    ForEach(KoreSettingsTab.allCases) { tab in
                        let tabSettings = settingMatches.filter { $0.tab == tab }
                        let tabPlaceholders = placeholderMatches.filter { $0.section.tab == tab }
                        if !tabSettings.isEmpty || !tabPlaceholders.isEmpty {
                            Section {
                                ForEach(tabSettings) { descriptor in
                                    VStack(alignment: .leading, spacing: 4) {
                                        HStack {
                                            Text(KoreSettingsSchema.groupTitle(tab: descriptor.tab, group: descriptor.group))
                                                .font(.caption2)
                                                .foregroundStyle(.secondary)
                                            Spacer()
                                            Button("Show in \(tab.title)") {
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
                                ForEach(tabPlaceholders, id: \.row.id) { item in
                                    VStack(alignment: .leading, spacing: 4) {
                                        HStack {
                                            Text(item.section.title)
                                                .font(.caption2)
                                                .foregroundStyle(.secondary)
                                            Spacer()
                                            Button("Show in \(tab.title)") {
                                                viewModel.reveal(id: item.row.id, in: tab)
                                            }
                                            .buttonStyle(.link)
                                            .font(.caption)
                                        }
                                        KoreSettingsPlaceholderRowView(
                                            row: item.row,
                                            highlightQuery: query,
                                            isSpotlighted: false
                                        )
                                    }
                                }
                            } header: {
                                Label(tab.title, systemImage: tab.systemImage)
                            }
                        }
                    }
                }
                .formStyle(.grouped)
                .koreScrollEdgeSoft(.top)
            }
        }
    }

    private func searchMatchCount(in tab: KoreSettingsTab, query: String) -> Int {
        let settingsCount = KoreSettingsSchema.search(query).filter { $0.tab == tab }.count
        let placeholderCount = KoreSettingsPlaceholderCatalog.search(query).filter { $0.section.tab == tab }.count
        return settingsCount + placeholderCount
    }

    private func totalSearchMatchCount(for query: String) -> Int {
        KoreSettingsSchema.search(query).count + KoreSettingsPlaceholderCatalog.search(query).count
    }
}
#endif
