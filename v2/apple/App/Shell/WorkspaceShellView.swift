#if os(macOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Target passed to `ShareSessionSheet` when sharing a session or pane.
struct ShareSheetTarget: Identifiable, Equatable {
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

/// Per-window shell state (Rex keeps it per `WorkspaceWindow`).
@MainActor
final class ShellState: ObservableObject {
    /// Workspace shows the unified `Host Node -> Session -> Tab -> Polymorphic Panel` stage
    /// (Terminal, Files, Browser, extensible panels in any split/floating layout).
    /// Overview is a lightweight optional summary across nodes & sessions.
    enum MainView: Hashable { case workspace, overview }
    enum SidebarMode: String, CaseIterable, Hashable { case workspace, activity, project }

    @Published var sidebarVisible = true
    @Published var sidebarWidth: CGFloat = ShellMetrics.sidebarWidth
    @Published var mainView: MainView = .workspace
    @Published var hostsCenterInitialTab: HostCommandCenterTab = .hosts
    @Published var shareSheetTarget: ShareSheetTarget?
    @Published var sidebarMode: SidebarMode = .workspace {
        didSet {
            let act = (sidebarMode == .activity)
            if showsActivity != act { showsActivity = act }
        }
    }
    @Published var showsActivity = false {
        didSet {
            if showsActivity && sidebarMode != .activity {
                sidebarMode = .activity
            } else if !showsActivity && sidebarMode == .activity {
                sidebarMode = .workspace
            }
        }
    }
    @Published var selectedHostFilter: String? = nil
    @Published var showNewTerminalPopover = false
    @Published var newTerminalDefaultCwd: String? = nil
    @Published var showHostsManagerSheet = false
    @Published var paletteVisible = false
    /// Add Remote Host or Edit Host, with its form.
    @Published var hostSheet: HostSheetRequest?
    /// A host waiting for "Remove Host" confirmation.
    @Published var hostToRemove: KoreHostProfile?
    @Published var collapsedSessions: Set<String> = []
    /// Live hovered pane ID so stacked sidebar icons animate the hovered pane to the front.
    @Published var hoveredPaneID: String? = nil
    /// The sidebar filter query.
    @Published var filterActive = false
    @Published var filterText = ""
    @Published var hostsPopover = false
    @Published var hostScope: HostScope = .all
    /// Points added to the terminal font size by `client.font.increase` and
    /// `client.font.decrease` or pinch-to-zoom; `client.font.reset` clears it.
    @Published var fontSizeOffset: Double = 0

    // MARK: Per-pane Find Bar
    @Published var findBarBlockID: String?
    @Published var findQuery: String = ""
    @Published var findCaseSensitive: Bool = false
    @Published private(set) var findMatches: [KoreTerminalPaneRenderState.SearchMatch] = []
    @Published private(set) var findCurrentIndex: Int?

    /// The window this shell is drawn in, for routing keys and menu
    /// commands to the frontmost workspace.
    weak var window: NSWindow?

    enum HostScope { case all, online }

    func toggleSidebar() { sidebarVisible.toggle() }

    /// Opens a first-class polymorphic File panel inside the active Tab (split right if a pane is open,
    /// otherwise a new Tab) instead of hijacking the entire window.
    func openFiles(path: String? = nil, in model: WorkspaceModel? = nil, asNewTab: Bool = false) {
        mainView = .workspace
        guard let targetModel = model ?? WorkspaceActions.shared.model else { return }
        let resolvedPath = (path?.isEmpty == false ? path! : "~")
        let cfg: [String: KoreJSONValue] = ["path": .string(resolvedPath)]
        Task {
            if asNewTab || targetModel.selectedWindow == nil {
                _ = await targetModel.createTab(flavor: .file, panelConfig: cfg)
            } else {
                _ = await targetModel.splitBlock(nil, direction: .horizontal, side: .after, flavor: .file, panelConfig: cfg)
            }
        }
    }

    /// Opens a first-class polymorphic Browser panel inside the active Tab (split right if a pane is open,
    /// otherwise a new Tab) instead of hijacking the entire window.
    func openBrowser(url: String? = nil, in model: WorkspaceModel? = nil, asNewTab: Bool = false) {
        mainView = .workspace
        guard let targetModel = model ?? WorkspaceActions.shared.model else { return }
        let cfg: [String: KoreJSONValue]? = (url?.isEmpty == false) ? ["url": .string(url!)] : nil
        Task {
            if asNewTab || targetModel.selectedWindow == nil {
                _ = await targetModel.createTab(flavor: .browser, panelConfig: cfg)
            } else {
                _ = await targetModel.splitBlock(nil, direction: .horizontal, side: .after, flavor: .browser, panelConfig: cfg)
            }
        }
    }

    func openHostsCenter(tab: HostCommandCenterTab = .hosts) {
        hostsCenterInitialTab = tab
        showHostsManagerSheet = true
    }

    func openShare(sessionID: String? = nil, blockID: String? = nil, title: String? = nil) {
        shareSheetTarget = ShareSheetTarget(sessionID: sessionID, blockID: blockID, title: title)
    }

    /// Smooth pinch-to-zoom adjustment keeping effective font size within 8...32 pt.
    func adjustPinchFontSize(by deltaPoints: Double) {
        let base = KoreSettingsWindowController.shared.store.number(forKey: "terminal.typography.size")
        let target = min(max(base + fontSizeOffset + deltaPoints, 8), 32)
        fontSizeOffset = target - base
    }

    func openFind(for blockID: String, in model: WorkspaceModel) {
        if findBarBlockID != blockID {
            findBarBlockID = blockID
        }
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
        if findMatches.isEmpty, !findQuery.isEmpty {
            refreshFindMatches(in: model, jumpToLatest: false)
        }
        guard !findMatches.isEmpty else { return }
        let next = ((findCurrentIndex ?? -1) + 1) % findMatches.count
        findCurrentIndex = next
        model.scrollTerminalToDocumentRow(blockID: blockID, row: findMatches[next].documentRow)
    }

    func findPrevious(in model: WorkspaceModel) {
        guard let blockID = findBarBlockID else { return }
        if findMatches.isEmpty, !findQuery.isEmpty {
            refreshFindMatches(in: model, jumpToLatest: true)
        }
        guard !findMatches.isEmpty else { return }
        let prev = ((findCurrentIndex ?? 0) - 1 + findMatches.count) % findMatches.count
        findCurrentIndex = prev
        model.scrollTerminalToDocumentRow(blockID: blockID, row: findMatches[prev].documentRow)
    }

    /// Rex's New Session: create a session and switch the window to it.
    func newSession(_ model: WorkspaceModel) async {
        await model.newSession()
    }
    func toggleCollapsed(_ session: String) {
        if collapsedSessions.contains(session) { collapsedSessions.remove(session) } else { collapsedSessions.insert(session) }
    }
}

/// Rex's main window: one surface with a full-height sidebar and the
/// session's panes on a card inset from the window edges.
struct WorkspaceShellView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @StateObject private var shell = ShellState()
    /// The Settings window's store; its choices drive the shell live.
    @ObservedObject private var settings = KoreSettingsWindowController.shared.store
    @ObservedObject private var advanced = KoreAdvancedAppearanceStore.shared
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var hoverSidebarReveal = false
    @State private var windowWidth: CGFloat = 1100

    private var toolbarLayout: String {
        settings.choice(forKey: "interface.toolbar.layout")
    }

    private var toolbarAutoHide: String {
        settings.choice(forKey: "interface.toolbar.auto_hide_toolbar")
    }

    private var effectiveSidebarVisible: Bool {
        if toolbarAutoHide == "hidden" { return false }
        if toolbarAutoHide == "on_hover" { return hoverSidebarReveal }
        return shell.sidebarVisible
    }

    private var maxAllowedSidebarWidth: CGFloat {
        min(ShellMetrics.sidebarMaxWidth, max(ShellMetrics.sidebarMinWidth, windowWidth - 320))
    }

    private var clampedSidebarWidth: CGFloat {
        min(max(shell.sidebarWidth, ShellMetrics.sidebarMinWidth), maxAllowedSidebarWidth)
    }

    private var effectiveTitlebarReserve: CGFloat {
        if effectiveSidebarVisible {
            if toolbarLayout == "right" || toolbarLayout == "below" {
                return ShellTitlebarReserve.trafficLightsOnly
            }
            return 0
        }
        return ShellTitlebarReserve.collapsedSidebar
    }

    private var autoHideEdgeAlignment: Alignment {
        switch toolbarLayout {
        case "right": return .trailing
        case "above": return .top
        case "below": return .bottom
        default: return .leading
        }
    }

    private var notificationAlignment: Alignment {
        switch settings.choice(forKey: "notifications.overview.position") {
        case "top_left": return .topLeading
        case "bottom_left": return .bottomLeading
        case "bottom_right": return .bottomTrailing
        default: return .topTrailing
        }
    }

    var body: some View {
        let bottomStripVisible = (toolbarLayout == "below" && effectiveSidebarVisible)
        Group {
            if toolbarLayout == "above" || toolbarLayout == "below" {
                VStack(spacing: 0) {
                    if toolbarLayout == "above", effectiveSidebarVisible {
                        HorizontalTabStrip(isTop: true)
                            .onHover { inside in
                                if !inside, toolbarAutoHide == "on_hover" { hoverSidebarReveal = false }
                            }
                    }
                    content
                        .padding(ShellMetrics.cardInset)
                        .environment(\.shellTitlebarReserve, effectiveTitlebarReserve)
                    if toolbarLayout == "below", effectiveSidebarVisible {
                        HorizontalTabStrip(isTop: false)
                            .onHover { inside in
                                if !inside, toolbarAutoHide == "on_hover" { hoverSidebarReveal = false }
                            }
                    }
                }
            } else {
                HStack(spacing: 0) {
                    if toolbarLayout != "right", effectiveSidebarVisible {
                        ShellSidebar(isRightDocked: false)
                            .environment(\.koreInsideGlassSurface, true)
                            .frame(width: clampedSidebarWidth)
                            .overlay(alignment: .trailing) {
                                SidebarResizeHandle(
                                    width: $shell.sidebarWidth,
                                    isRightDocked: false,
                                    maxWidth: maxAllowedSidebarWidth
                                )
                            }
                            .onHover { inside in
                                if !inside, toolbarAutoHide == "on_hover" { hoverSidebarReveal = false }
                            }
                            .transition(.move(edge: .leading))
                    }
                    content
                        .padding(.vertical, ShellMetrics.cardInset)
                        .padding(.trailing, toolbarLayout == "right" && effectiveSidebarVisible ? 0 : ShellMetrics.cardInset)
                        .padding(.leading, toolbarLayout != "right" && effectiveSidebarVisible ? 0 : ShellMetrics.cardInset)
                        .environment(\.shellTitlebarReserve, effectiveTitlebarReserve)
                    if toolbarLayout == "right", effectiveSidebarVisible {
                        ShellSidebar(isRightDocked: true)
                            .environment(\.koreInsideGlassSurface, true)
                            .frame(width: clampedSidebarWidth)
                            .overlay(alignment: .leading) {
                                SidebarResizeHandle(
                                    width: $shell.sidebarWidth,
                                    isRightDocked: true,
                                    maxWidth: maxAllowedSidebarWidth
                                )
                            }
                            .onHover { inside in
                                if !inside, toolbarAutoHide == "on_hover" { hoverSidebarReveal = false }
                            }
                            .transition(.move(edge: .trailing))
                    }
                }
            }
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { newWidth in
            if newWidth > 0 { windowWidth = newWidth }
        }
        .overlay(alignment: autoHideEdgeAlignment) {
            if toolbarAutoHide == "on_hover", !hoverSidebarReveal {
                let isHorizontal = (toolbarLayout == "above" || toolbarLayout == "below")
                Color.clear
                    .frame(width: isHorizontal ? nil : 10, height: isHorizontal ? 10 : nil)
                    .contentShape(Rectangle())
                    .onHover { if $0 { hoverSidebarReveal = true } }
            }
        }
        .overlay(alignment: .topLeading) {
            if !effectiveSidebarVisible {
                CollapsedSidebarToggleButton()
                    .padding(.leading, 86)
                    .padding(.top, 13)
                    .transition(.opacity.combined(with: .scale(scale: 0.92, anchor: .leading)))
            }
        }
        .background(
            WindowBackdrop(
                toolbarLayout: toolbarLayout,
                sidebarShown: effectiveSidebarVisible,
                sidebarWidthOverride: clampedSidebarWidth
            )
            .ignoresSafeArea()
        )
        .ignoresSafeArea(.container, edges: .top)
        .animation(KoreAnimationStyle.snappy.animation(reduceMotion: reduceMotion), value: effectiveSidebarVisible)
        .animation(KoreAnimationStyle.snappy.animation(reduceMotion: reduceMotion), value: shell.mainView)
        .background(WorkspaceWindowChrome { window in
            shell.window = window
            window.title = SidebarText.windowTitle(model)
            WorkspaceActions.shared.register(shell)
        })
        .onChange(of: SidebarText.windowTitle(model)) { _, title in shell.window?.title = title }
        .environmentObject(shell)
        .environment(\.koreTheme, scheme == .dark ? .koreDark : .merinoLight)
        .modifier(ShellSettingsEnvironment(settings: settings, advanced: advanced, fontSizeOffset: shell.fontSizeOffset))
        .sheet(item: $shell.hostSheet) { request in
            HostEditorSheet(draft: request.draft)
                .environment(\.koreInsideGlassSurface, true)
                .environmentObject(model)
                .environmentObject(shell)
        }
        .sheet(isPresented: $shell.showHostsManagerSheet) {
            HostCommandCenterSheet(initialTab: shell.hostsCenterInitialTab) {
                shell.showHostsManagerSheet = false
            }
            .environment(\.koreInsideGlassSurface, true)
            .environmentObject(model)
            .environmentObject(shell)
        }
        .sheet(item: $shell.shareSheetTarget) { target in
            ShareSessionSheet(
                sessionID: target.sessionID,
                blockID: target.blockID,
                sessionTitle: target.title
            ) {
                shell.shareSheetTarget = nil
            }
            .environment(\.koreInsideGlassSurface, true)
            .environmentObject(model)
        }
        .background {
            // A second presenter: the trust prompt can follow the host sheet.
            Color.clear.sheet(item: $model.trustPrompt) { prompt in
                TrustPromptSheet(prompt: prompt).environmentObject(model)
            }
        }
        .modifier(RemoveHostAlert(shell: shell))
        .overlay(alignment: .top) { banners }
        .overlay(alignment: notificationAlignment) { notificationToasts }
        .overlay(alignment: .bottom) {
            VStack(spacing: 8) {
                if let undoBanner = model.undoBanner {
                    UndoCloseFloatingBanner(banner: undoBanner)
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                }
                SequenceHintView()
            }
            .padding(.bottom, bottomStripVisible ? 52 : 14)
            .animation(.spring(response: 0.28, dampingFraction: 0.86), value: model.undoBanner)
        }
        .frame(minWidth: 640, minHeight: 420)
    }

    @ViewBuilder private var notificationToasts: some View {
        let enabled = settings.bool(forKey: "notifications.macos.terminal_notifications")
        if enabled, !model.terminalNotifications.isEmpty {
            VStack(alignment: .trailing, spacing: 8) {
                ForEach(Array(model.terminalNotifications.prefix(3))) { note in
                    HStack(alignment: .top, spacing: 10) {
                        Image(systemName: "bell.badge.fill")
                            .font(.system(size: 14))
                            .foregroundStyle(Color.accentColor)
                            .padding(.top, 2)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(note.title.isEmpty ? ShellL10n.tr("workspace.notification.default_title") : note.title)
                                .font(.system(size: 12, weight: .semibold))
                                .lineLimit(1)
                            if !note.body.isEmpty {
                                Text(note.body)
                                    .font(.system(size: 11))
                                    .foregroundStyle(.secondary)
                                    .lineLimit(3)
                            }
                        }
                        Spacer(minLength: 4)
                        Button { model.dismissNotification(note) } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(ShellL10n.tr("workspace.notification.dismiss"))
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 9)
                    .frame(width: 280, alignment: .leading)
                    .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .shadow(color: .black.opacity(0.16), radius: 12, y: 4)
                }
            }
            .padding(16)
            .padding(.top, notificationAlignment == .topTrailing || notificationAlignment == .topLeading ? 26 : 0)
        }
    }

    @ViewBuilder private var content: some View {
        if !model.connected {
            ConnectEmptyState()
        } else if shell.mainView == .overview {
            OverviewDashboardView()
        } else if let window = model.selectedWindow {
            // The selected session's active window: its tiled layer and its
            // floating layers, as `session.view` describes them.
            WindowLayoutView(window: window)
        } else if model.sessions.isEmpty {
            emptyCard {
                ContentUnavailableView {
                    Label(ShellL10n.tr("workspace.empty.sessions.title"), systemImage: "terminal")
                } description: {
                    Text(ShellL10n.tr("workspace.empty.sessions.desc"))
                } actions: {
                    Button(ShellL10n.tr("workspace.empty.sessions.action")) {
                        shell.newTerminalDefaultCwd = nil
                        shell.showNewTerminalPopover = true
                    }
                    .koreGlassButton(prominent: true)
                }
            }
        } else {
            // A session with no windows (all its blocks are detached).
            emptyCard {
                ContentUnavailableView {
                    Label(ShellL10n.tr("workspace.empty.tabs.title"), systemImage: "rectangle.on.rectangle")
                } actions: {
                    Button(ShellL10n.tr("workspace.empty.tabs.action")) { Task { await model.newTab() } }
                        .koreGlassButton(prominent: true)
                }
            }
        }
    }

    private func emptyCard<C: View>(@ViewBuilder _ inner: () -> C) -> some View {
        inner()
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: ShellMetrics.cardRadius, style: .continuous))
    }

    /// Rex's floating notices (`FloatingNotice`): errors, reconnecting.
    @ViewBuilder private var banners: some View {
        VStack(spacing: 6) {
            if let error = model.error {
                Notice(symbol: "exclamationmark.triangle", text: error, action: (ShellL10n.tr("workspace.banner.dismiss"), { model.error = nil }))
            }
            if model.connected, case .failed(let message) = model.terminalState, model.terminalShouldRetry {
                Notice(symbol: "wifi.exclamationmark", text: ShellL10n.tr("workspace.banner.disconnected", message),
                       action: (ShellL10n.tr("workspace.banner.reconnect"), { model.reconnectTerminal() }))
            } else if model.connected, case .reconnecting = model.terminalState {
                Notice(symbol: "arrow.triangle.2.circlepath", text: ShellL10n.tr("workspace.banner.reconnecting"), action: nil)
            }
        }
        .padding(.top, 14)
    }
}

private struct Notice: View {
    let symbol: String
    let text: String
    let action: (String, () -> Void)?

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: symbol)
            Text(text).lineLimit(2)
            if let action { Button(action.0, action: action.1).buttonStyle(.borderless) }
        }
        .font(.system(size: 12))
        .padding(.horizontal, 12).padding(.vertical, 7)
        .koreGlassSurface(.regular, in: Capsule())
        .shadow(color: .black.opacity(0.08), radius: 8, y: 2)
    }
}

/// How much of a pane header's leading end the window chrome covers. With
/// the sidebar hidden, the traffic lights and Show Sidebar sit over the
/// top-left card's header: Rex moves that header's Move handle from card
/// x+6 to x+122 (title at x=451 in a window at 321, card at 329). The
/// header of the card at the window's top-left corner adds this much
/// leading space.
enum ShellTitlebarReserve {
    /// Traffic lights only (`x: 18..80`, right/below-docked visible sidebar with no toggle button).
    static let trafficLightsOnly: CGFloat = 78
    /// Collapsed sidebar: traffic lights (`x: 18..80`) + single compact `◫` button (`x: 86..114`),
    /// leaving generous width for the top-left pane title & actions even in narrow splits.
    static let collapsedSidebar: CGFloat = 114
    /// Backwards-compatible alias.
    static let hiddenSidebar: CGFloat = collapsedSidebar
}

private struct ShellTitlebarReserveKey: EnvironmentKey {
    static let defaultValue: CGFloat = 0
}

extension EnvironmentValues {
    var shellTitlebarReserve: CGFloat {
        get { self[ShellTitlebarReserveKey.self] }
        set { self[ShellTitlebarReserveKey.self] = newValue }
    }
}

/// Drag the sidebar's inner edge to resize it (`SidebarResizeHandle`).
private struct SidebarResizeHandle: View {
    @Binding var width: CGFloat
    var isRightDocked: Bool = false
    var maxWidth: CGFloat = ShellMetrics.sidebarMaxWidth
    @State private var start: CGFloat?
    @State private var hovering = false

    var body: some View {
        Color.clear
            .frame(width: 6)
            .contentShape(Rectangle())
            .onHover { inside in
                guard inside != hovering else { return }
                hovering = inside
                if inside { NSCursor.resizeLeftRight.push() } else { NSCursor.pop() }
            }
            .onDisappear {
                if hovering {
                    NSCursor.pop()
                    hovering = false
                }
            }
            .gesture(DragGesture(minimumDistance: 1, coordinateSpace: .global)
                .onChanged { value in
                    let base = start ?? width
                    if start == nil { start = width }
                    let delta = isRightDocked ? -value.translation.width : value.translation.width
                    width = min(max(base + delta, ShellMetrics.sidebarMinWidth), max(ShellMetrics.sidebarMinWidth, maxWidth))
                }
                .onEnded { _ in start = nil })
            .onTapGesture(count: 2) {
                withAnimation(.spring(response: 0.24, dampingFraction: 0.85)) {
                    width = ShellMetrics.sidebarWidth
                }
            }
            .help(ShellL10n.tr("shell.sidebar.resize.help"))
            .offset(x: isRightDocked ? -3 : 3)
    }
}

/// Single compact quiet sidebar toggle button shown inline beside macOS traffic lights
/// when the sidebar is collapsed (matching Rex's serene collapsed chrome).
private struct CollapsedSidebarToggleButton: View {
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme
    @State private var hovering = false

    var body: some View {
        Button {
            WorkspaceActions.shared.perform("client.sidebar.toggle")
        } label: {
            Image(systemName: "sidebar.leading")
                .font(.system(size: 13.5, weight: .medium))
                .foregroundStyle(hovering ? theme.primaryText : theme.secondaryText)
                .frame(width: 28, height: 26)
                .background(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(hovering ? ShellColors.chromeHover(scheme) : Color.clear)
                )
                .contentShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .animation(.easeOut(duration: 0.12), value: hovering)
        .paneTooltip(ShellL10n.tr("shell.sidebar.a11y.show"), shortcut: "⌘B")
        .accessibilityLabel(Text(ShellL10n.tr("shell.sidebar.a11y.show")))
    }
}

/// Bottom-center Liquid Glass floating Undo-Close Capsule Banner (matching Web `V21WindowStage.tsx`).
struct UndoCloseFloatingBanner: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.koreTheme) private var theme
    let banner: KoreUndoCloseBanner

    var body: some View {
        HStack(spacing: 10) {
            Text(ShellL10n.tr("workspace.undo.closed", banner.label))
                .font(.system(size: 12))
                .foregroundStyle(theme.primaryText)
                .lineLimit(1)

            Button {
                Task { _ = await model.undoClose() }
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "arrow.uturn.backward")
                        .font(.system(size: 10.5, weight: .semibold))
                    Text(ShellL10n.tr("workspace.undo.action"))
                        .font(.system(size: 11.5, weight: .semibold))
                    Text("⇧⌘Z")
                        .font(.system(size: 10, design: .monospaced))
                        .opacity(0.75)
                }
                .padding(.horizontal, 9)
                .frame(height: 24)
            }
            .koreGlassButton(prominent: true)

            Button {
                model.dismissUndoBanner()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)
                    .frame(width: 20, height: 20)
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .help(ShellL10n.tr("workspace.undo.dismiss"))
        }
        .padding(.leading, 14)
        .padding(.trailing, 8)
        .padding(.vertical, 6)
        .koreGlassSurface(.regular, in: Capsule())
        .shadow(color: .black.opacity(0.20), radius: 14, y: 5)
    }
}

/// Horizontal tab strip shown at the top or bottom of the window when
/// `interface.toolbar.layout == "above"` or `"below"`.
private struct HorizontalTabStrip: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme
    let isTop: Bool

    var body: some View {
        HStack(spacing: 6) {
            if isTop {
                Color.clear.frame(width: 82, height: 1)
            } else {
                Color.clear.frame(width: 8, height: 1)
            }

            // Compact workbench navigation controls so top/bottom strip modes retain full navigation.
            HStack(spacing: 3) {
                stripIconButton(
                    symbol: "sidebar.leading",
                    active: false,
                    help: ShellL10n.tr("shell.toolbar.hide")
                ) {
                    WorkspaceActions.shared.perform("client.sidebar.toggle")
                }

                if model.connected {
                    stripIconButton(
                        symbol: "square.grid.2x2",
                        active: shell.mainView == .overview,
                        help: ShellL10n.tr("shell.toolbar.overview")
                    ) {
                        shell.mainView = (shell.mainView == .overview) ? .workspace : .overview
                    }

                    stripIconButton(
                        symbol: "folder",
                        active: false,
                        help: ShellL10n.tr("panel.action.split_right_file")
                    ) {
                        let cwd = model.selectedBlock.flatMap { PaneTitle.cwd(model.block($0)) }
                        shell.openFiles(path: cwd, in: model)
                    }

                    stripIconButton(
                        symbol: "globe",
                        active: false,
                        help: ShellL10n.tr("panel.action.split_right_browser")
                    ) {
                        shell.openBrowser(in: model)
                    }
                }
            }

            Divider()
                .frame(height: 16)
                .opacity(0.45)

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 4) {
                    ForEach(model.tabOrder, id: \.self) { tab in
                        let selected = model.selectedTab == tab && shell.mainView == .workspace
                        let title = model.window(tab).map { SidebarText.tabTitle($0, in: model) } ?? tab.windowID
                        Button {
                            model.select(tab: tab)
                            shell.mainView = .workspace
                        } label: {
                            HStack(spacing: 5) {
                                Text(title)
                                    .font(.system(size: 12, weight: selected ? .semibold : .regular))
                                    .lineLimit(1)
                                    .frame(maxWidth: 160)
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(
                                Capsule().fill(selected ? Color.accentColor.opacity(0.22) : Color.primary.opacity(0.05))
                            )
                        }
                        .buttonStyle(.plain)
                    }
                }
            }

            HStack(spacing: 4) {
                Button {
                    shell.newTerminalDefaultCwd = nil
                    shell.showNewTerminalPopover.toggle()
                } label: {
                    Image(systemName: "plus").font(.system(size: 12, weight: .semibold))
                        .frame(width: 24, height: 24)
                        .background(ShellColors.chromeControl(scheme), in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(theme.primaryText)
                .disabled(!model.connected)
                .help(ShellL10n.tr("shell.toolbar.new_terminal"))
                .popover(isPresented: $shell.showNewTerminalPopover, arrowEdge: isTop ? .bottom : .top) {
                    NewTerminalPopoverView(defaultCwd: shell.newTerminalDefaultCwd) {
                        shell.showNewTerminalPopover = false
                    }
                    .environment(\.koreInsideGlassSurface, true)
                    .environmentObject(model)
                    .environmentObject(shell)
                }

                stripIconButton(
                    symbol: "server.rack",
                    active: shell.showHostsManagerSheet,
                    help: ShellL10n.tr("shell.toolbar.hosts")
                ) {
                    shell.openHostsCenter(tab: .hosts)
                }

                stripIconButton(
                    symbol: "gearshape",
                    active: false,
                    help: ShellL10n.tr("shell.toolbar.settings")
                ) {
                    WorkspaceActions.shared.perform("client.settings")
                }
            }
            .padding(.trailing, 10)
        }
        .frame(height: isTop ? ShellMetrics.titlebarRowHeight : 36)
    }

    private func stripIconButton(symbol: String, active: Bool, help: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(active ? Color.accentColor : theme.secondaryText)
                .frame(width: 26, height: 24)
                .background(
                    Capsule().fill(active ? Color.accentColor.opacity(0.16) : ShellColors.chromeControl(scheme))
                )
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .help(help)
    }
}
#endif

#if os(macOS)
/// Maps the Settings store's Rex setting values onto KoreDesign's
/// environment (`interface.panes.density`, `interface.panes.headers`,
/// `interface.appearance.style`, `interface.appearance.scheme`).
struct ShellSettingsEnvironment: ViewModifier {
    @ObservedObject var settings: KoreSettingsStore
    @ObservedObject var advanced: KoreAdvancedAppearanceStore
    var fontSizeOffset: Double = 0
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    private var style: KoreAppearanceStyle {
        settings.choice(forKey: "interface.appearance.style") == "classic" ? .classic : .glass
    }

    func body(content: Content) -> some View {
        let appearance = KoreAdvancedAppearance(windowTransparency: advanced.windowTransparency,
                                                backgroundBlur: advanced.backgroundBlur)
        let radiusOverride: CGFloat? = advanced.glassCornerRadius > 0 ? CGFloat(advanced.glassCornerRadius) : nil
        content
            .environment(\.koreTerminalFont, font)
            .environment(\.korePaneDensity, settings.choice(forKey: "interface.panes.density") == "compact" ? .compact : .comfortable)
            .environment(\.korePaneHeaderVisibility, headers)
            .environment(\.koreAppearanceStyle, style)
            .environment(\.korePaneFill, PaneFill.resolve(style: style, reduceTransparency: reduceTransparency,
                                                          appearance: appearance, cornerRadiusOverride: radiusOverride))
            .preferredColorScheme(scheme)
            .onAppear { syncOptionAsAlt() }
            .onChange(of: settings.choice(forKey: "terminal.keyboard.option")) { _, _ in syncOptionAsAlt() }
    }

    private func syncOptionAsAlt() {
        let value = KoreOptionAsAlt.fromSetting(settings.choice(forKey: "terminal.keyboard.option"))
        KoreOptionAsAlt.setSettingProvider { value }
    }

    /// Rex clamps the font size to the setting's 6...72 pt range.
    private var font: KoreTerminalFontChoice {
        let family = settings.string(forKey: "terminal.typography.font")
        let size = min(max(settings.number(forKey: "terminal.typography.size") + fontSizeOffset, 6), 72)
        return KoreTerminalFontChoice(name: family.isEmpty || family == "SF Mono" ? nil : family, size: size)
    }

    private var headers: KorePaneHeaderVisibility {
        switch settings.choice(forKey: "interface.panes.headers") {
        case "on_hover": return .onHover
        case "hidden": return .hidden
        default: return .always
        }
    }

    private var scheme: ColorScheme? {
        switch settings.choice(forKey: "interface.appearance.scheme") {
        case "light": return .light
        case "dark": return .dark
        default: return nil
        }
    }
}
#endif
