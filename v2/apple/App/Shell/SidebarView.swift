#if os(macOS)
import SwiftUI
import KoreDesign
import KoreProtocol

/// Rex's full-height sidebar: the top row holds the traffic lights then
/// the sidebar toggle, Activity, Command Palette and New Tab buttons; the
/// list groups Host → Session → Tab; the footer has the host filter, New
/// Session and hosts buttons.
struct ShellSidebar: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme

    var body: some View {
        VStack(spacing: 0) {
            topRow
            ScrollView {
                LazyVStack(alignment: .leading, spacing: ShellMetrics.rowSpacing) {
                    if model.connected { hostSection } else { disconnectedRow }
                }
                .padding(.horizontal, 10)
                .padding(.top, 6)
                .padding(.bottom, 12)
            }
            .koreScrollEdgeSoft(.vertical)
            footer
        }
        .frame(maxHeight: .infinity)
    }

    private var topRow: some View {
        HStack(spacing: 2) {
            Color.clear.frame(width: ShellMetrics.trafficLightsWidth)
            Spacer(minLength: 0)
            ToolbarIconButton(symbol: "sidebar.left", title: "Toggle Sidebar") { shell.toggleSidebar() }
            ToolbarIconButton(symbol: shell.showsActivity ? "eye.fill" : "eye", title: "View Activity") {
                shell.showsActivity.toggle()
            }
            ToolbarIconButton(symbol: "command", title: "Command Palette") { shell.paletteVisible.toggle() }
            ToolbarIconButton(symbol: "plus", title: "New Tab") { Task { await model.createBlock() } }
                .disabled(!model.connected)
        }
        .padding(.trailing, 8)
        .frame(height: ShellMetrics.titlebarRowHeight)
        .background(WindowDragArea())
    }

    private var disconnectedRow: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("No Server").font(.system(size: 12, weight: .semibold)).foregroundStyle(theme.secondaryText)
            Button("Connect…") { shell.showConnection = true }
                .koreGlassButton()
        }
        .padding(.horizontal, 6)
        .padding(.top, 8)
    }

    @ViewBuilder private var hostSection: some View {
        HostHeaderRow(host: model.host)
        if shell.showsActivity {
            ActivityList()
        } else {
            ForEach(model.sessions, id: \.self) { session in
                SessionHeaderRow(session: session)
                if !shell.collapsedSessions.contains(session) {
                    ForEach(tabs(in: session), id: \.self) { id in
                        TabRow(blockID: id)
                    }
                }
            }
            if model.sessions.isEmpty {
                Text("No Sessions").font(.system(size: 12)).foregroundStyle(theme.tertiaryText).padding(.leading, 6)
            }
        }
    }

    /// v2.0 has one window per session, so each pane is shown as a tab
    /// row, in layout order.
    private func tabs(in session: String) -> [String] {
        let ids = model.blocks.filter { $0.sessionID == session }.map(\.id)
        guard let root = model.effectiveLayoutTree?.root else { return ids }
        let ordered = SplitTree.leaves(root).filter(ids.contains)
        return ordered + ids.filter { !ordered.contains($0) }
    }

    private var footer: some View {
        HStack(spacing: 2) {
            ToolbarIconButton(symbol: "line.3.horizontal.decrease", title: "Filter Hosts") {}
                .disabled(true)
            Spacer()
            Button { Task { await model.createBlock() } } label: {
                Label("New Session", systemImage: "plus")
                    .font(.system(size: 12, weight: .medium))
                    .labelStyle(.titleAndIcon)
            }
            .buttonStyle(.plain)
            .foregroundStyle(theme.secondaryText)
            .disabled(!model.connected)
            .help("New Local Session")
            Spacer()
            ToolbarIconButton(symbol: "globe", title: "Remote Hosts") { shell.showConnection = true }
        }
        .padding(.horizontal, 8)
        .frame(height: ShellMetrics.footerHeight)
    }
}

struct ToolbarIconButton: View {
    @Environment(\.koreTheme) private var theme
    @Environment(\.isEnabled) private var isEnabled
    let symbol: String
    let title: String
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 13, weight: .regular))
                .frame(width: 28, height: 26)
                .background(hovering && isEnabled ? Color.primary.opacity(0.07) : .clear,
                            in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(theme.secondaryText)
        .onHover { hovering = $0 }
        .help(title)
        .accessibilityLabel(Text(title))
    }
}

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
        .padding(.horizontal, 6)
        .frame(height: 22)
    }

    private var name: String {
        guard let host else { return "Server" }
        return host.label.isEmpty ? host.hostname : host.label
    }
}

private struct SessionHeaderRow: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let session: String
    @State private var hovering = false

    var body: some View {
        let collapsed = shell.collapsedSessions.contains(session)
        HStack(spacing: 4) {
            Text(session)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(theme.primaryText)
                .lineLimit(1)
            Spacer()
            if hovering {
                Button { Task { await model.createBlock() } } label: { Image(systemName: "plus") }
                    .buttonStyle(.plain).help("New Tab")
            }
            Button { shell.toggleCollapsed(session) } label: {
                Image(systemName: "chevron.down").rotationEffect(.degrees(collapsed ? -90 : 0))
            }
            .buttonStyle(.plain)
            .help(collapsed ? "Expand Session" : "Collapse Session")
        }
        .font(.system(size: 10, weight: .semibold))
        .foregroundStyle(theme.secondaryText)
        .padding(.horizontal, 6)
        .frame(height: 24)
        .padding(.top, 6)
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .onTapGesture { model.select(session: session) }
    }
}

/// A tab row: glyph, title and dim cwd, inside a rounded capsule when it
/// is selected.
private struct TabRow: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme
    let blockID: String
    @State private var hovering = false

    var body: some View {
        let block = model.block(blockID)
        let selected = model.selectedBlock == blockID
        HStack(spacing: 8) {
            Image(systemName: PaneTitle.glyph(block))
                .font(.system(size: 12))
                .foregroundStyle(theme.secondaryText)
                .frame(width: 16)
            Text(PaneTitle.title(block, fallback: blockID))
                .font(.system(size: 13, weight: selected ? .medium : .regular))
                .foregroundStyle(theme.primaryText)
                .lineLimit(1)
            if let cwd = PaneTitle.cwd(block) {
                Text(cwd).font(.system(size: 12)).foregroundStyle(theme.tertiaryText).lineLimit(1).truncationMode(.head)
            }
            Spacer(minLength: 4)
            if let state = ActivityState(block: block), state != .idle {
                ActivityBadge(state: state)
            }
        }
        .padding(.horizontal, 8)
        .frame(height: ShellMetrics.rowHeight)
        .background {
            if selected {
                RoundedRectangle(cornerRadius: ShellMetrics.rowRadius, style: .continuous)
                    .fill(ShellColors.selectedRow(scheme))
            } else if hovering {
                RoundedRectangle(cornerRadius: ShellMetrics.rowRadius, style: .continuous)
                    .fill(ShellColors.selectedRow(scheme).opacity(0.5))
            }
        }
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .onTapGesture {
            if let session = block?.sessionID, session != model.selectedSession { model.select(session: session) }
            model.select(block: blockID)
        }
        .contextMenu {
            Button("Split Pane Right") { Task { await model.split(block: blockID, direction: "right") } }
            Button("Split Pane Down") { Task { await model.split(block: blockID, direction: "down") } }
            Divider()
            Button("Close Tab") { Task { await model.closeBlock(blockID) } }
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

/// The Activity view: every reporting process, by priority.
private struct ActivityList: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.koreTheme) private var theme

    var body: some View {
        let items = model.blocks.compactMap { b in ActivityState(block: b).map { (b, $0) } }
            .sorted { $0.1 < $1.1 }
        if items.isEmpty {
            Text("No Activity").font(.system(size: 12)).foregroundStyle(theme.tertiaryText).padding(.leading, 6)
        }
        ForEach(ActivityState.allCases, id: \.self) { state in
            let group = items.filter { $0.1 == state }
            if !group.isEmpty {
                Text(state.title).font(.system(size: 11, weight: .semibold)).foregroundStyle(theme.secondaryText)
                    .padding(.horizontal, 6).padding(.top, 6)
                ForEach(group, id: \.0.id) { item in
                    TabRow(blockID: item.0.id)
                }
            }
        }
    }
}
#endif
