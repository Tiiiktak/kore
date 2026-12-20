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
        // Observe ONLY this pane's live entry so stream tracking/start updates
        // re-evaluate this pane alone and never sibling panes.
        let entry = model.livePanes.entry(for: id)
        let _ = entry.started
        if let screen = model.terminalScreen(for: id) {
            TerminalMetalScreenView(id: id, screen: screen, liveEntry: entry)
        } else {
            TerminalMetalScreenView(id: id, screen: nil, liveEntry: entry)
        }
    }
}

/// Memoizes `PaneTheme.recolor` per `(sourceID, generation, theme, cursorConfig)`
/// so unrelated SwiftUI body passes (focus, hover, sidebar toggles) never re-copy
/// and recolor every cell of the terminal grid on MainActor.
@MainActor
private final class TerminalRecolorCache {
    struct Key: Equatable {
        var sourceID: UInt64
        var generation: UInt64
        var isDark: Bool
        var presetID: String
        var forceCursor: Bool
        var cursorStyle: String
        var cursorBlink: Bool
    }

    private var lastKey: Key?
    private var lastGrid: KoreTerminalGrid?

    func grid(
        from raw: KoreTerminalGrid,
        scheme: ColorScheme,
        presetID: String,
        forceCursor: Bool,
        cursorStyle: String,
        cursorBlink: Bool
    ) -> KoreTerminalGrid {
        #if os(macOS)
        let key = Key(
            sourceID: raw.sourceID,
            generation: raw.generation,
            isDark: scheme == .dark,
            presetID: presetID,
            forceCursor: forceCursor,
            cursorStyle: cursorStyle,
            cursorBlink: cursorBlink
        )
        if raw.sourceID != 0, key == lastKey, let cached = lastGrid {
            return cached
        }
        var out = PaneTheme.recolor(raw, for: scheme)
        if forceCursor || out.cursor.shape == .block {
            switch cursorStyle {
            case "bar": out.cursor.shape = .bar
            case "underline": out.cursor.shape = .underline
            case "block": out.cursor.shape = .block
            default: break
            }
        }
        if forceCursor {
            out.cursor.blinking = cursorBlink
        } else if cursorBlink {
            out.cursor.blinking = true
        }
        if raw.sourceID != 0 {
            lastKey = key
            lastGrid = out
        }
        return out
        #else
        return raw
        #endif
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
    let liveEntry: PaneLiveEntry
    @ObservedObject private var screen: KoreTerminalPaneScreen
    @State private var recolorCache = TerminalRecolorCache()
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

    init(id: String, screen: KoreTerminalPaneScreen?, liveEntry: PaneLiveEntry) {
        self.id = id
        self.liveEntry = liveEntry
        self._screen = ObservedObject(wrappedValue: screen ?? Self.placeholderScreen(id))
    }

    @MainActor private static func placeholderScreen(_ id: String) -> KoreTerminalPaneScreen {
        KoreTerminalPaneScreen.placeholder(blockID: id)
    }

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
                TerminalLiveStatusBadge(entry: liveEntry)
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
        .overlay(alignment: .bottomLeading) {
            if screen.scrollOffset > 0 {
                Button { model.scrollTerminalToBottom(blockID: id) } label: {
                    Label(ShellL10n.tr("pane.scroll_bottom", screen.scrollOffset), systemImage: "arrow.down.to.line")
                        .monospacedDigit()
                        .contentTransition(.numericText(value: Double(screen.scrollOffset)))
                }
                .font(.caption)
                .buttonStyle(.borderless)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .koreGlassSurface(.interactive(), in: .capsule)
                .padding(10)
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
        let presetID = scheme == .dark ? themes.darkThemeID : themes.lightThemeID
        return recolorCache.grid(
            from: grid,
            scheme: scheme,
            presetID: presetID,
            forceCursor: settings.bool(forKey: "terminal.cursor.force"),
            cursorStyle: settings.choice(forKey: "terminal.cursor.style"),
            cursorBlink: settings.bool(forKey: "terminal.cursor.blink")
        )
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
        TerminalLivePlaceholderView(entry: liveEntry)
    }

    /// Same bounds as the ANSI fallback renderer.
    private func reportSize(_ layout: KoreTerminalLayout) {
        guard layout.cols > 0, layout.rows > 0 else { return }
        model.reportTerminalSize(blockID: id,
                                 cols: max(20, min(500, layout.cols)),
                                 rows: max(5, min(200, layout.rows)))
    }
}

/// Isolated status badge observing ONLY `entry.started` and `entry.pendingInputCount`,
/// preventing input-ack updates from invalidating `TerminalMetalScreenView`.
private struct TerminalLiveStatusBadge: View {
    let entry: PaneLiveEntry

    var body: some View {
        if !entry.started || entry.pendingInputCount > 0 {
            HStack(spacing: 6) {
                if entry.pendingInputCount > 0 {
                    Label("\(entry.pendingInputCount)", systemImage: "arrow.triangle.2.circlepath")
                        .labelStyle(.iconOnly)
                        .help("Pending input acknowledgements: \(entry.pendingInputCount)")
                }
                Circle()
                    .fill(entry.started ? .green : .orange)
                    .frame(width: 7, height: 7)
            }
            .font(.caption)
            .padding(8)
            .koreGlassSurface(.interactive(), in: .capsule)
            .padding(8)
            .allowsHitTesting(false)
        }
    }
}

private struct TerminalLivePlaceholderView: View {
    let entry: PaneLiveEntry

    var body: some View {
        VStack(spacing: 8) {
            Image(systemName: "terminal")
                .font(.title2)
            Text(entry.started ? "Waiting for Output" : "Connecting…")
                .font(.callout.weight(.medium))
            if let error = entry.lastError, !error.isEmpty {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .multilineTextAlignment(.center)
            }
        }
        .foregroundStyle(.secondary)
        .allowsHitTesting(false)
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
