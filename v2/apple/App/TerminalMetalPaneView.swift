import SwiftUI
import KoreProtocol
import KoreTerminalCore

/// The terminal font: Settings' `terminal.typography.font` and `.size`,
/// plus the window's `client.font.increase` / `.decrease` offset.
struct KoreTerminalFontChoice: Equatable {
    /// Nil is the system monospaced font (SF Mono).
    var name: String?
    var size: CGFloat = 13
}

private struct KoreTerminalFontKey: EnvironmentKey {
    static let defaultValue = KoreTerminalFontChoice()
}

extension EnvironmentValues {
    var koreTerminalFont: KoreTerminalFontChoice {
        get { self[KoreTerminalFontKey.self] }
        set { self[KoreTerminalFontKey.self] = newValue }
    }
}

/// A live pane drawn by the Metal renderer from the pane's VT engine grid.
///
/// The view reports how many cells fit (from the renderer's cell metrics)
/// so the PTY can be resized to match, and covers itself with the input
/// view for keyboard input, mouse reporting, selection and scrolling.
struct TerminalMetalPaneView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String

    var body: some View {
        // The screen exists once the pane is tracked; `terminalPanes`
        // changes then, which re-runs this body.
        if let screen = model.terminalScreen(for: id) {
            TerminalMetalScreenView(id: id, screen: screen)
        } else {
            TerminalMetalScreenView(id: id, screen: nil)
        }
    }
}

/// Draws one pane's grid. It observes the pane's `KoreTerminalPaneScreen`,
/// so a published grid invalidates this view and nothing above it.
private struct TerminalMetalScreenView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String
    @ObservedObject private var screen: KoreTerminalPaneScreen
    @State private var layout: KoreTerminalLayout?
    /// IME marked text and its caret (in Characters), drawn at the cursor.
    @State private var markedText = ""
    @State private var markedCaret: Int?
    @Environment(\.koreTerminalFont) private var font
    /// Light draws the grid in the light palette (`PaneTheme`).
    @Environment(\.colorScheme) private var scheme
    #if os(macOS)
    @Environment(\.korePaneFill) private var fill
    private var clearBackground: Bool { fill.terminalIsClear }
    #else
    private let clearBackground = false
    #endif

    init(id: String, screen: KoreTerminalPaneScreen?) {
        self.id = id
        self._screen = ObservedObject(wrappedValue: screen ?? Self.placeholderScreen(id))
    }

    @MainActor private static func placeholderScreen(_ id: String) -> KoreTerminalPaneScreen {
        KoreTerminalPaneScreen.placeholder(blockID: id)
    }

    private var pane: KoreTerminalPaneState? { model.terminalPane(for: id) }
    private var isActive: Bool { model.selectedBlock == id }

    /// Drawn until the first snapshot arrives, in the engine theme's colours.
    private static let emptyGrid: KoreTerminalGrid = {
        var grid = KoreTerminalGrid(cols: 1, rows: 1,
                                    defaultForeground: KoreVTTheme.kore.foreground,
                                    defaultBackground: KoreVTTheme.kore.background)
        grid.cursor.visible = false
        return grid
    }()

    var body: some View {
        ZStack {
            KoreMetalTerminalView(
                grid: Self.themed(screen.grid ?? Self.emptyGrid, scheme),
                selection: screen.selection,
                isFocused: isActive,
                preedit: preedit,
                fontName: font.name,
                fontSize: font.size,
                theme: Self.renderTheme(scheme),
                // In Glass the card behind draws the tinted background.
                drawsOpaqueBackground: !clearBackground,
                onLayoutChange: { next in
                    layout = next
                    reportSize(next)
                }
            )
            if screen.grid == nil {
                placeholder
            }
        }
        .overlay {
            TerminalInputBridge(
                blockID: id,
                isActive: isActive,
                keyboard: model.terminalKeyboard(blockID: id) { text, caret in
                    markedText = text
                    markedCaret = caret
                },
                pointer: pointer
            )
        }
        .overlay(alignment: .topTrailing) { TerminalStatusBadge(pane: pane) }
        // SwiftUI may reuse this view (and its Metal view) for another
        // block; that block needs the size too.
        .onChange(of: id) { _, _ in
            if let layout { reportSize(layout) }
            markedText = ""
            markedCaret = nil
        }
        .overlay(alignment: .bottomTrailing) {
            if screen.scrollOffset > 0 {
                Button { model.scrollTerminalToBottom(blockID: id) } label: {
                    #if os(iOS)
                    Label("Bottom (\(screen.scrollOffset))", systemImage: "arrow.down.to.line")
                    #else
                    Label("回到底部（\(screen.scrollOffset) 行）", systemImage: "arrow.down.to.line")
                    #endif
                }
                .font(.caption)
                .buttonStyle(.borderless)
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(.regularMaterial, in: Capsule())
                .padding(8)
            }
        }
    }

    private static func themed(_ grid: KoreTerminalGrid, _ scheme: ColorScheme) -> KoreTerminalGrid {
        #if os(macOS)
        PaneTheme.recolor(grid, for: scheme)
        #else
        grid
        #endif
    }

    private static func renderTheme(_ scheme: ColorScheme) -> KoreRenderTheme {
        #if os(macOS)
        PaneTheme.renderTheme(scheme)
        #else
        .standard
        #endif
    }

    /// The marked text placed at the cursor of the published grid, so it
    /// follows the cursor while output arrives during composition.
    private var preedit: KorePreedit? {
        // Only on the live screen: a scrolled-back grid's cursor is not
        // where the text goes (the view scrolls to the bottom on composing).
        guard !markedText.isEmpty, screen.scrollOffset == 0, let cursor = screen.grid?.cursor else { return nil }
        return KorePreedit(text: markedText, cursorCol: cursor.col, cursorRow: cursor.row, caret: markedCaret)
    }

    private var pointer: TerminalPointerConfig {
        let id = id
        let model = model
        return TerminalPointerConfig(
            cellSize: layout?.metrics.pointSize ?? CGSize(width: 8, height: 16),
            contentInset: KoreMetalTerminalView.contentInset,
            onActivate: { if model.selectedBlock != id { model.select(block: id) } },
            onWheel: { model.terminalWheel(blockID: id, lines: $0, cell: $1, modifiers: $2) },
            onSelectionBegin: { model.beginTerminalSelection(blockID: id, at: $0, rectangular: $1, granularity: $2) },
            onSelectionExtend: { model.extendTerminalSelection(blockID: id, to: $0) },
            onSelectionClear: { model.clearTerminalSelection(blockID: id) },
            onSelectAll: { model.selectAllTerminal(blockID: id) },
            onAutoscroll: { model.autoscrollTerminalSelection(blockID: id, toward: $0) },
            selectedText: { model.terminalSelectedText(blockID: id) },
            reportsMouse: { model.terminalReportsMouse(blockID: id) },
            onMouse: { model.sendTerminalMouse(blockID: id, $0, button: $1, cell: $2, modifiers: $3, buttonsHeld: $4) },
            acceptsWheel: { model.terminalCanScroll(blockID: id) }
        )
    }

    private var placeholder: some View {
        VStack(spacing: 8) {
            Image(systemName: "terminal")
                .font(.title2)
            Text(pane?.started == true ? "Waiting for Output" : "Connecting…")
                .font(.callout.weight(.medium))
            if let error = pane?.lastError, !error.isEmpty {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .multilineTextAlignment(.center)
            }
        }
        .foregroundStyle(.secondary)
        .allowsHitTesting(false)
    }

    /// Same bounds as the ANSI fallback renderer.
    private func reportSize(_ layout: KoreTerminalLayout) {
        guard layout.cols > 0, layout.rows > 0 else { return }
        model.reportTerminalSize(blockID: id,
                                 cols: max(20, min(500, layout.cols)),
                                 rows: max(5, min(200, layout.rows)))
    }
}
