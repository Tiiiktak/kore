import SwiftUI
import KoreDesign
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
    #if os(macOS)
    @EnvironmentObject private var shell: ShellState
    @ObservedObject private var settings = KoreSettingsWindowController.shared.store
    @ObservedObject private var themes = KoreThemeSelectionStore.shared
    #endif
    let id: String
    @ObservedObject private var screen: KoreTerminalPaneScreen
    @State private var layout: KoreTerminalLayout?
    /// IME marked text and its caret (in Characters), drawn at the cursor.
    @State private var markedText = ""
    @State private var markedCaret: Int?
    @State private var hoveredLink: KoreHoveredLink?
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
                grid: themed(screen.grid ?? Self.emptyGrid, scheme),
                selection: screen.selection,
                hoveredLink: hoveredLink,
                findHighlights: findHighlights,
                isFocused: isActive,
                preedit: preedit,
                fontName: font.name,
                fontSize: font.size,
                theme: renderTheme(scheme),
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
        .overlay(alignment: .topTrailing) {
            VStack(alignment: .trailing, spacing: 6) {
                #if os(macOS)
                if shell.findBarBlockID == id {
                    TerminalFindBar(blockID: id)
                        .padding(.top, 6)
                        .padding(.trailing, 8)
                }
                #endif
                TerminalStatusBadge(pane: pane)
            }
        }
        // SwiftUI may reuse this view (and its Metal view) for another
        // block; that block needs the size too.
        .onChange(of: id) { _, _ in
            if let layout { reportSize(layout) }
            markedText = ""
            markedCaret = nil
            hoveredLink = nil
        }
        .overlay(alignment: .bottomTrailing) {
            if screen.scrollOffset > 0 {
                Button { model.scrollTerminalToBottom(blockID: id) } label: {
                    Label("Scroll to Bottom (\(screen.scrollOffset) lines)", systemImage: "arrow.down.to.line")
                }
                .font(.caption)
                .buttonStyle(.borderless)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .koreGlassSurface(.interactive(), in: .capsule)
                .padding(8)
            }
        }
    }

    private var findHighlights: [KoreFindHighlight] {
        #if os(macOS)
        guard shell.findBarBlockID == id, !shell.findMatches.isEmpty else { return [] }
        // Reference `screen.scrollOffset` and `screen.grid?.generation` so highlights update as we scroll.
        _ = screen.scrollOffset
        _ = screen.grid?.generation
        return model.visibleTerminalFindHighlights(blockID: id, matches: shell.findMatches, currentIndex: shell.findCurrentIndex)
        #else
        return []
        #endif
    }

    private func themed(_ grid: KoreTerminalGrid, _ scheme: ColorScheme) -> KoreTerminalGrid {
        #if os(macOS)
        var out = PaneTheme.recolor(grid, for: scheme)
        let forceCursor = settings.bool(forKey: "terminal.cursor.force")
        let configuredStyle = settings.choice(forKey: "terminal.cursor.style")
        if forceCursor || out.cursor.shape == .block {
            switch configuredStyle {
            case "bar": out.cursor.shape = .bar
            case "underline": out.cursor.shape = .underline
            case "block": out.cursor.shape = .block
            default: break
            }
        }
        let configuredBlink = settings.bool(forKey: "terminal.cursor.blink")
        if forceCursor {
            out.cursor.blinking = configuredBlink
        } else if configuredBlink {
            out.cursor.blinking = true
        }
        return out
        #else
        return grid
        #endif
    }

    private func renderTheme(_ scheme: ColorScheme) -> KoreRenderTheme {
        #if os(macOS)
        _ = themes.darkThemeID
        _ = themes.lightThemeID
        return PaneTheme.renderTheme(scheme)
        #else
        return .standard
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
        #if os(macOS)
        let shell = shell
        #endif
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
            acceptsWheel: { model.terminalCanScroll(blockID: id) },
            hyperlinkAt: { model.terminalHyperlink(at: $0, blockID: id) },
            onHoveredLinkChange: { hoveredLink = $0 },
            onOpenURL: { model.openURL($0) },
            onFocusChange: { model.sendTerminalFocus(blockID: id, focused: $0) },
            onPinchZoom: { delta in
                #if os(macOS)
                shell.adjustPinchFontSize(by: delta)
                #endif
            }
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

#if os(macOS)
/// Liquid Glass in-pane Find Bar (`⌘F`) searching scrollback + live viewport.
private struct TerminalFindBar: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    let blockID: String
    @FocusState private var queryFocused: Bool

    private var countLabel: String {
        guard !shell.findQuery.isEmpty else { return "" }
        guard !shell.findMatches.isEmpty, let idx = shell.findCurrentIndex else { return "0 / 0" }
        return "\(idx + 1) / \(shell.findMatches.count)"
    }

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
            TextField("Find in terminal…", text: $shell.findQuery)
                .textFieldStyle(.plain)
                .font(.system(size: 12))
                .frame(width: 170)
                .focused($queryFocused)
                .onSubmit {
                    if NSEvent.modifierFlags.contains(.shift) {
                        shell.findPrevious(in: model)
                    } else {
                        shell.findNext(in: model)
                    }
                }
                .onExitCommand { shell.closeFind() }
                .onChange(of: shell.findQuery) { _, _ in
                    shell.refreshFindMatches(in: model, jumpToLatest: true)
                }
            if !countLabel.isEmpty {
                Text(countLabel)
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(shell.findMatches.isEmpty ? Color.red : Color.secondary)
                    .fixedSize()
            }
            Button {
                shell.findCaseSensitive.toggle()
                shell.refreshFindMatches(in: model, jumpToLatest: true)
            } label: {
                Text("Aa")
                    .font(.system(size: 11, weight: .semibold))
                    .padding(.horizontal, 5)
                    .padding(.vertical, 2)
                    .background(
                        RoundedRectangle(cornerRadius: 4, style: .continuous)
                            .fill(shell.findCaseSensitive ? Color.accentColor.opacity(0.22) : Color.clear)
                    )
                    .foregroundStyle(shell.findCaseSensitive ? Color.accentColor : Color.secondary)
            }
            .buttonStyle(.plain)
            .help("Match Case")
            Divider().frame(height: 14)
            Button { shell.findPrevious(in: model) } label: {
                Image(systemName: "chevron.up").font(.system(size: 11, weight: .semibold))
            }
            .buttonStyle(.plain)
            .disabled(shell.findMatches.isEmpty)
            .help("Previous Match (⇧⌘G)")
            Button { shell.findNext(in: model) } label: {
                Image(systemName: "chevron.down").font(.system(size: 11, weight: .semibold))
            }
            .buttonStyle(.plain)
            .disabled(shell.findMatches.isEmpty)
            .help("Next Match (⌘G)")
            Button { shell.closeFind() } label: {
                Image(systemName: "xmark").font(.system(size: 11, weight: .semibold))
            }
            .buttonStyle(.plain)
            .help("Close Find Bar (Esc)")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .shadow(color: .black.opacity(0.16), radius: 10, y: 3)
        .onAppear { queryFocused = true }
    }
}
#endif
