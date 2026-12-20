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
        let query = viewModel.trimmedQuery

        return ScrollViewReader { proxy in
            Form {
                if tab == .general {
                    KoreSettingsGeneralView(highlightQuery: query, spotlightID: viewModel.spotlightID)
                }
                if tab == .remoteHosts {
                    RemoteHostsSettingsSection()
                }
                if tab == .shortcuts {
                    ShortcutsSettingsSection(spotlightActionID: $viewModel.editingShortcutActionID)
                }
                if tab == .themes {
                    ThemesGallerySettingsSection()
                }
                if tab == .integrations {
                    KoreSettingsIntegrationsView(highlightQuery: query, spotlightID: viewModel.spotlightID)
                }
                if tab == .developer {
                    KoreSettingsDeveloperView(highlightQuery: query, spotlightID: viewModel.spotlightID)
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
                if tab == .terminal {
                    KoreSettingsTrustedLinksSection()
                }
                if tab == .notifications {
                    KoreSettingsNotificationsExtraSection()
                }
                if tab == .remoteHosts {
                    KoreSettingsRemoteExtraViews(spotlightID: viewModel.spotlightID)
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
        let liveSectionMatches = KoreSettingsLiveSectionIndex.search(query)

        return Group {
            if settingMatches.isEmpty && liveSectionMatches.isEmpty {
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
                        let tabLiveSections = liveSectionMatches.filter { $0.tab == tab }
                        if !tabSettings.isEmpty || !tabLiveSections.isEmpty {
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
                                ForEach(tabLiveSections) { entry in
                                    HStack(spacing: 10) {
                                        Image(systemName: entry.systemImage)
                                            .foregroundStyle(Color.accentColor)
                                            .frame(width: 18)
                                        VStack(alignment: .leading, spacing: 2) {
                                            Text(koreHighlightedText(entry.title, query: query))
                                                .font(.body)
                                            Text(koreHighlightedText(entry.description, query: query))
                                                .font(.caption)
                                                .foregroundStyle(.secondary)
                                        }
                                        Spacer()
                                        Button("Open in \(tab.title)") {
                                            viewModel.reveal(id: entry.id, in: tab)
                                        }
                                        .buttonStyle(.link)
                                        .font(.caption)
                                    }
                                    .padding(.vertical, 2)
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
        let liveCount = KoreSettingsLiveSectionIndex.search(query).filter { $0.tab == tab }.count
        return settingsCount + liveCount
    }

    private func totalSearchMatchCount(for query: String) -> Int {
        KoreSettingsSchema.search(query).count + KoreSettingsLiveSectionIndex.search(query).count
    }
}

/// Search index for live custom SwiftUI Settings sections across all 9 tabs.
private struct KoreSettingsLiveSectionEntry: Identifiable {
    let id: String
    let tab: KoreSettingsTab
    let title: String
    let description: String
    let keywords: String
    let systemImage: String
}

private enum KoreSettingsLiveSectionIndex {
    static let all: [KoreSettingsLiveSectionEntry] = [
        KoreSettingsLiveSectionEntry(id: "general.startup.login", tab: .general, title: "Open Kore at Login", description: "Manage Launch at Login with macOS ServiceManagement (SMAppService).", keywords: "startup login launch boot", systemImage: "power"),
        KoreSettingsLiveSectionEntry(id: "general.identity.device_label", tab: .general, title: "Device Label", description: "Custom client label sent to connected daemons via client.set_label.", keywords: "identity name client label", systemImage: "laptopcomputer"),
        KoreSettingsLiveSectionEntry(id: "general.devices.ios", tab: .general, title: "Companion Devices (QR Pairing)", description: "Mint a single-use pairing QR code and 6-digit verify code for iOS & iPadOS.", keywords: "qr pair iphone ipad companion", systemImage: "qrcode"),
        KoreSettingsLiveSectionEntry(id: "general.about.version", tab: .general, title: "Version, Build & Update Channel", description: "App version, daemon version, libghostty-vt engine, update channel, and Copy Version Info.", keywords: "about version update stable beta copy", systemImage: "info.circle"),
        KoreSettingsLiveSectionEntry(id: "terminal.trusted_links.list", tab: .terminal, title: "Trusted Link Schemes", description: "Allowlist of URL schemes that open directly from OSC 8 terminal hyperlinks.", keywords: "links urls schemes osc8", systemImage: "link"),
        KoreSettingsLiveSectionEntry(id: "notifications.test", tab: .notifications, title: "Test Notifications & Webhooks", description: "Send a live macOS test notification or test daemon webhook channels.", keywords: "test notification banner webhook sound", systemImage: "bell.badge"),
        KoreSettingsLiveSectionEntry(id: "remote.paired.qr", tab: .remoteHosts, title: "Pairing QR & Paired Devices", description: "Generate QR pairing links and inspect or revoke paired client devices.", keywords: "pair qr devices revoke token", systemImage: "qrcode"),
        KoreSettingsLiveSectionEntry(id: "remote.tunnels", tab: .remoteHosts, title: "Active Port Forwards (Tunnels)", description: "Create, inspect, and remove live TCP port forwards on the connected daemon.", keywords: "tunnel port forward tcp listen", systemImage: "arrow.left.arrow.right"),
        KoreSettingsLiveSectionEntry(id: "remote.server.status", tab: .remoteHosts, title: "Server & Network Status", description: "Live daemon PID, listeners, TLS fingerprint, pairing window, and Tailscale state.", keywords: "server status listeners tls tailscale uptime", systemImage: "server.rack"),
        KoreSettingsLiveSectionEntry(id: "integrations.agents.install", tab: .integrations, title: "Coding Agents (Skills, Hooks & ACP)", description: "Live check for Claude, Codex, Gemini, Universal Skill, and one-click kore skill setup.", keywords: "claude codex gemini skill hooks acp agent", systemImage: "cpu"),
        KoreSettingsLiveSectionEntry(id: "integrations.permissions.privacy", tab: .integrations, title: "macOS Privacy Permissions", description: "Live Accessibility, Screen Recording, ~/.ssh, and Camera permission status.", keywords: "privacy accessibility screen recording ssh camera permissions", systemImage: "hand.raised"),
        KoreSettingsLiveSectionEntry(id: "developer.diagnostics.tools", tab: .developer, title: "Live Telemetry & Debug Report", description: "WebSocket state, RTT ms, last_seq, kore.toml Reveal in Finder, Copy Debug Report, Reset Caches.", keywords: "telemetry ws rtt seq debug report kore.toml reset reconnect", systemImage: "wrench.and.screwdriver"),
    ]

    static func search(_ query: String) -> [KoreSettingsLiveSectionEntry] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return [] }
        let terms = trimmed.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
        return all.filter { entry in
            let haystack = "\(entry.tab.title) \(entry.title) \(entry.description) \(entry.keywords)".lowercased()
            return terms.allSatisfy { haystack.contains($0) }
        }
    }
}
#endif
