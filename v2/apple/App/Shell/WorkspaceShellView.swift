#if os(macOS)
import SwiftUI
import KoreDesign
import KoreProtocol

/// Per-window shell state (Rex keeps it per `WorkspaceWindow`).
@MainActor
final class ShellState: ObservableObject {
    @Published var sidebarVisible = true
    @Published var sidebarWidth: CGFloat = ShellMetrics.sidebarWidth
    @Published var showsActivity = false
    @Published var paletteVisible = false
    @Published var showConnection = false
    @Published var collapsedSessions: Set<String> = []
    /// The footer's Filter field (Rex turns the footer into it from Filter
    /// Hosts) and the hosts popover's choice.
    @Published var filterActive = false
    @Published var filterText = ""
    @Published var hostsPopover = false
    @Published var hostScope: HostScope = .all
    /// A session opened from New Session: the window shows it as its only
    /// pane, as Rex switches the window to the new session, until another
    /// tab is selected. (The v2.0 daemon keeps one layout tree per host, so
    /// the new block is also in the shared split.)
    @Published var soloBlock: String?
    /// Points added to the terminal font size by `client.font.increase` and
    /// `client.font.decrease`; `client.font.reset` clears it.
    @Published var fontSizeOffset: Double = 0
    /// The window this shell is drawn in, for routing keys and menu
    /// commands to the frontmost workspace.
    weak var window: NSWindow?

    enum HostScope { case all, online }

    func toggleSidebar() { sidebarVisible.toggle() }

    /// Rex's New Session: create a session and switch the window to it,
    /// alone.
    func newSession(_ model: WorkspaceModel) async {
        let before = Set(model.blocks.map(\.id))
        await model.createBlock()
        if let id = model.selectedBlock, !before.contains(id) { soloBlock = id }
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
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        HStack(spacing: 0) {
            if shell.sidebarVisible {
                ShellSidebar()
                    .frame(width: shell.sidebarWidth)
                    .overlay(alignment: .trailing) { SidebarResizeHandle(width: $shell.sidebarWidth) }
                    .transition(.move(edge: .leading))
            }
            // Rex keeps the pane header inline with the traffic lights when
            // the sidebar hides: the card keeps its 8 pt inset and only Show
            // Sidebar stays, over the header's leading end.
            content
                .padding(.vertical, ShellMetrics.cardInset)
                .padding(.trailing, ShellMetrics.cardInset)
                .padding(.leading, shell.sidebarVisible ? 0 : ShellMetrics.cardInset)
                .environment(\.shellTitlebarReserve, shell.sidebarVisible ? 0 : ShellTitlebarReserve.hiddenSidebar)
        }
        .overlay(alignment: .topLeading) {
            SidebarToggleButton()
                .offset(x: SidebarMetrics.hideSidebarFrame.minX, y: SidebarMetrics.hideSidebarFrame.minY)
        }
        .background(WindowBackdrop().ignoresSafeArea())
        .ignoresSafeArea(.container, edges: .top)
        .animation(KoreAnimationStyle.snappy.animation(reduceMotion: reduceMotion), value: shell.sidebarVisible)
        .background(WorkspaceWindowChrome { window in
            shell.window = window
            window.title = SidebarText.windowTitle(model)
            WorkspaceActions.shared.register(shell)
        })
        .onChange(of: SidebarText.windowTitle(model)) { _, title in shell.window?.title = title }
        .onChange(of: model.selectedBlock) { _, selected in
            if let solo = shell.soloBlock, selected != solo { shell.soloBlock = nil }
        }
        .environmentObject(shell)
        .environment(\.koreTheme, scheme == .dark ? .koreDark : .merinoLight)
        .modifier(ShellSettingsEnvironment(settings: settings, fontSizeOffset: shell.fontSizeOffset))
        .sheet(isPresented: $shell.showConnection) { ConnectionView() }
        .overlay(alignment: .top) { banners }
        .overlay(alignment: .bottom) { SequenceHintView() }
        .frame(minWidth: 520, minHeight: 360)
    }

    @ViewBuilder private var content: some View {
        if !model.connected {
            emptyCard {
                ContentUnavailableView {
                    Label("Connect to Kore", systemImage: "server.rack")
                } description: {
                    Text("Enter a Kore v2 server address to see its sessions.")
                } actions: {
                    Button("Connect…") { shell.showConnection = true }.koreGlassButton(prominent: true)
                }
            }
        } else if model.sessionBlocks.isEmpty {
            emptyCard {
                ContentUnavailableView {
                    Label("No Sessions", systemImage: "terminal")
                } actions: {
                    Button("New Session") { Task { await model.createBlock() } }.koreGlassButton(prominent: true)
                }
            }
        } else if let solo = shell.soloBlock, model.selectedBlock == solo, model.block(solo) != nil {
            PaneCardView(id: solo)
        } else if let window = model.objectModel?.view.windows.first,
                  let selected = model.selectedBlock, window.layers.contains(where: { $0.layout?.contains(selected) == true }) {
            WindowLayoutView(window: window)
        } else if let first = model.sessionBlocks.first {
            // A detached block (not in the layout tree) is shown on its own.
            PaneCardView(id: model.selectedBlock ?? first.id)
        }
    }

    private func emptyCard<C: View>(@ViewBuilder _ inner: () -> C) -> some View {
        inner()
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color(nsColor: .textBackgroundColor), ignoresSafeAreaEdges: [])
            .clipShape(RoundedRectangle(cornerRadius: ShellMetrics.cardRadius, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: ShellMetrics.cardRadius, style: .continuous)
                .strokeBorder(ShellColors.cardBorder(scheme), lineWidth: 1))
    }

    /// Rex's floating notices (`FloatingNotice`): errors, reconnecting.
    @ViewBuilder private var banners: some View {
        VStack(spacing: 6) {
            if let error = model.error {
                Notice(symbol: "exclamationmark.triangle", text: error, action: ("Dismiss", { model.error = nil }))
            }
            if model.connected, case .failed(let message) = model.terminalState, model.terminalShouldRetry {
                Notice(symbol: "wifi.exclamationmark", text: "Disconnected: \(message)",
                       action: ("Reconnect", { model.reconnectTerminal() }))
            } else if model.connected, case .reconnecting = model.terminalState {
                Notice(symbol: "arrow.triangle.2.circlepath", text: "Reconnecting…", action: nil)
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
    static let hiddenSidebar: CGFloat = 116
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

/// Drag the sidebar's trailing edge to resize it (`SidebarResizeHandle`).
private struct SidebarResizeHandle: View {
    @Binding var width: CGFloat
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
            .gesture(DragGesture(minimumDistance: 1, coordinateSpace: .global)
                .onChanged { value in
                    let base = start ?? width
                    if start == nil { start = width }
                    width = min(max(base + value.translation.width, ShellMetrics.sidebarMinWidth), ShellMetrics.sidebarMaxWidth)
                }
                .onEnded { _ in start = nil })
            .offset(x: 3)
    }
}
#endif

#if os(macOS)
/// Maps the Settings store's Rex setting values onto KoreDesign's
/// environment (`interface.panes.density`, `interface.panes.headers`,
/// `interface.appearance.style`, `interface.appearance.scheme`).
struct ShellSettingsEnvironment: ViewModifier {
    @ObservedObject var settings: KoreSettingsStore
    var fontSizeOffset: Double = 0
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    private var style: KoreAppearanceStyle {
        settings.choice(forKey: "interface.appearance.style") == "classic" ? .classic : .glass
    }

    func body(content: Content) -> some View {
        content
            .environment(\.koreTerminalFont, font)
            .environment(\.korePaneDensity, settings.choice(forKey: "interface.panes.density") == "compact" ? .compact : .comfortable)
            .environment(\.korePaneHeaderVisibility, headers)
            .environment(\.koreAppearanceStyle, style)
            .environment(\.korePaneFill, PaneFill.resolve(style: style, reduceTransparency: reduceTransparency))
            .preferredColorScheme(scheme)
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
