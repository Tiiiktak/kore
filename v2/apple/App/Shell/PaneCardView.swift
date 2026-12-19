#if os(macOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// One pane: Rex's rounded card with a header (program glyph, title, dim
/// cwd, and the split-right, split-down, float, zoom and close buttons)
/// over a terminal that fills the rest of the card. Rex has no quick-key
/// row or metadata footer on macOS.
struct PaneCardView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.korePaneDensity) private var density
    @Environment(\.korePaneHeaderVisibility) private var headerVisibility
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme
    @Environment(\.korePaneFill) private var fill
    let id: String
    @State private var hovering = false

    private var isFocused: Bool { model.selectedBlock == id }
    private var block: KoreBlock? { model.block(id) }

    var body: some View {
        VStack(spacing: 0) {
            if headerVisibility == .always {
                header.frame(height: ShellMetrics.headerHeight(density))
            }
            terminal
        }
        .overlay(alignment: .top) {
            if headerVisibility == .onHover, hovering {
                header
                    .frame(height: density.floatingHeaderHeight)
                    .koreGlassSurface(.regular, in: Capsule())
                    .padding(.horizontal, 8)
                    .padding(.top, 6)
                    .transition(.opacity)
            }
        }
        .background(PaneChrome.background.opacity(fill.opacity))
        .environment(\.colorScheme, PaneChrome.isDark ? .dark : .light)
        .clipShape(RoundedRectangle(cornerRadius: density.paneRadius, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: density.paneRadius, style: .continuous)
                .strokeBorder(isFocused ? theme.activePaneBorder.opacity(0.55) : ShellColors.cardBorder(scheme),
                              lineWidth: isFocused ? 1.5 : 1)
        )
        .onHover { hovering = $0 }
        .animation(.easeOut(duration: 0.12), value: hovering)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text(PaneTitle.title(block, fallback: id)))
    }

    private var header: some View {
        HStack(spacing: 6) {
            Image(systemName: PaneTitle.glyph(block))
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(.secondary)
                .frame(width: 16)
            Text(PaneTitle.title(block, fallback: id))
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.primary)
                .lineLimit(1)
            if let cwd = PaneTitle.cwd(block) {
                Text(cwd)
                    .font(.system(size: 12))
                    .foregroundStyle(.tertiary)
                    .lineLimit(1)
                    .truncationMode(.head)
            }
            Spacer(minLength: 0)
        }
        .padding(.leading, 10)
        .padding(.trailing, hovering ? 126 : 6)
        .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
        .overlay(alignment: .trailing) {
            // Rex shows the header actions on hover, over the title's end.
            if hovering {
                PaneHeaderButtons(id: id).padding(.trailing, 6)
            }
        }
        .clipped()
        .contentShape(Rectangle())
        .background(WindowDragArea().opacity(headerVisibility == .always ? 1 : 0))
        .onTapGesture { model.select(block: id) }
    }

    @ViewBuilder private var terminal: some View {
        Group {
            if KoreTerminalStreamController.usesEngine {
                TerminalMetalPaneView(id: id)
            } else {
                TerminalViewportView(
                    pane: model.terminalPane(for: id),
                    isActive: isFocused,
                    onInput: { bytes in model.sendTerminalInput(blockID: id, bytes: bytes) },
                    onResize: { cols, rows in model.reportTerminalSize(blockID: id, cols: cols, rows: rows) },
                    onLoadScrollback: { model.loadScrollback(blockID: id) }
                )
            }
        }
        .padding(.horizontal, density.terminalPaddingH)
        .padding(.vertical, density.terminalPaddingV)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .simultaneousGesture(TapGesture().onEnded { model.select(block: id) })
    }
}

/// Rex's pane header actions, left to right: Split Right, Split Down,
/// Float, Zoom, Close (`PaneHeaderActions`). Splits happen at once, with
/// no confirmation, like Rex.
struct PaneHeaderButtons: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.koreTheme) private var theme
    let id: String

    var body: some View {
        HStack(spacing: 2) {
            button("rectangle.split.2x1", "Split Pane Right") { await model.split(block: id, direction: "right") }
            button("rectangle.split.1x2", "Split Pane Down") { await model.split(block: id, direction: "down") }
            button("rectangle.on.rectangle", "Float Pane", enabled: false) {}
            let zoomed = model.effectiveZoomedBlock == id
            button(zoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                   zoomed ? "Unzoom Pane" : "Zoom Pane") { await model.zoom(block: id) }
            button("xmark", "Close Pane") { await model.closeBlock(id) }
        }
    }

    private func button(_ symbol: String, _ title: String, enabled: Bool = true,
                        action: @escaping () async -> Void) -> some View {
        Button { Task { await action() } } label: {
            Image(systemName: symbol)
                .font(.system(size: 11, weight: .medium))
                .frame(width: 22, height: 20)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(.secondary)
        .disabled(!enabled || model.busy)
        .help(title)
        .accessibilityLabel(Text(title))
    }
}

/// The card takes the terminal's background, so the padding and the
/// header blend with the program (Rex's "Fill Padding with Program
/// Colors", on by default), and its text contrasts with it.
enum PaneChrome {
    static var background: Color {
        let c = KoreVTTheme.kore.background
        return Color(red: c.red, green: c.green, blue: c.blue)
    }
    static var isDark: Bool {
        let c = KoreVTTheme.kore.background
        return 0.2126 * c.red + 0.7152 * c.green + 0.0722 * c.blue < 0.5
    }
}

/// What a pane shows as its title, cwd and glyph.
enum PaneTitle {
    static func title(_ block: KoreBlock?, fallback: String) -> String {
        guard let block else { return fallback }
        if let custom = block.customTitle, !custom.isEmpty { return custom }
        if !block.title.isEmpty { return block.title }
        if let fg = block.fgProcess, !fg.isEmpty { return fg }
        return block.name.isEmpty ? fallback : block.name
    }

    /// The cwd with a home directory shortened to `~`, as Rex shows it.
    static func cwd(_ block: KoreBlock?) -> String? {
        guard let cwd = block?.cwd, !cwd.isEmpty else { return nil }
        return abbreviate(cwd)
    }

    static func abbreviate(_ path: String) -> String {
        if path == "/root" || path.hasPrefix("/root/") { return "~" + path.dropFirst(5) }
        for prefix in ["/home/", "/Users/"] where path.hasPrefix(prefix) {
            let rest = path.dropFirst(prefix.count)
            guard let slash = rest.firstIndex(of: "/") else { return "~" }
            return "~" + rest[slash...]
        }
        return path
    }

    /// SF Symbols stand in for Rex's program glyph set.
    static func glyph(_ block: KoreBlock?) -> String {
        let program = (block?.agent?.provider ?? block?.fgProcess ?? "").lowercased()
        switch program {
        case let p where ["claude", "codex", "agy", "gemini", "opencode", "cursor", "pi"].contains(where: p.contains):
            return "sparkles"
        case let p where ["vim", "nvim", "nano", "emacs", "hx"].contains(p): return "pencil"
        case let p where ["ssh", "mosh"].contains(p): return "network"
        case let p where ["python", "python3", "node", "ruby", "irb"].contains(p): return "chevron.left.forwardslash.chevron.right"
        case let p where ["top", "htop", "btop"].contains(p): return "gauge.with.dots.needle.33percent"
        default: return "apple.terminal"
        }
    }
}
#endif
