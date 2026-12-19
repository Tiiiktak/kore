#if os(iOS)
import SwiftUI
import KoreProtocol
import KoreTerminalCore

/// iOS/iPadOS terminal pane renderer supporting per-window active selection (N8),
/// per-scene sticky Ctrl (N6), and controlled PTY size reporting (never reporting off-screen
/// pager panes or sizes narrower than the pane's real visible minimum).
struct IOSTerminalPaneView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String
    let isActive: Bool
    let stickyModifiers: IOSStickyModifierState
    var reportsSize: Bool = true
    var minimumColsToReport: Int = 20
    let onActivate: () -> Void

    var body: some View {
        if KoreTerminalStreamController.usesEngine {
            IOSTerminalMetalPaneView(
                id: id,
                isActive: isActive,
                stickyModifiers: stickyModifiers,
                reportsSize: reportsSize,
                minimumColsToReport: minimumColsToReport,
                onActivate: onActivate
            )
        } else {
            TerminalViewportView(
                pane: model.terminalPane(for: id),
                isActive: isActive,
                onInput: { bytes in model.sendTerminalInput(blockID: id, bytes: bytes) },
                onResize: { cols, rows in
                    guard reportsSize, cols >= minimumColsToReport, rows >= 5 else { return }
                    model.reportTerminalSize(blockID: id, cols: cols, rows: rows)
                },
                onLoadScrollback: { model.loadScrollback(blockID: id) }
            )
        }
    }
}

private struct IOSTerminalMetalPaneView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String
    let isActive: Bool
    let stickyModifiers: IOSStickyModifierState
    let reportsSize: Bool
    let minimumColsToReport: Int
    let onActivate: () -> Void

    var body: some View {
        if let screen = model.terminalScreen(for: id) {
            IOSTerminalMetalScreenView(
                id: id,
                screen: screen,
                isActive: isActive,
                stickyModifiers: stickyModifiers,
                reportsSize: reportsSize,
                minimumColsToReport: minimumColsToReport,
                onActivate: onActivate
            )
        } else {
            IOSTerminalMetalScreenView(
                id: id,
                screen: nil,
                isActive: isActive,
                stickyModifiers: stickyModifiers,
                reportsSize: reportsSize,
                minimumColsToReport: minimumColsToReport,
                onActivate: onActivate
            )
        }
    }
}

private struct IOSTerminalMetalScreenView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String
    @ObservedObject private var screen: KoreTerminalPaneScreen
    let isActive: Bool
    let stickyModifiers: IOSStickyModifierState
    let reportsSize: Bool
    let minimumColsToReport: Int
    let onActivate: () -> Void

    @State private var layout: KoreTerminalLayout?
    @State private var markedText = ""
    @State private var markedCaret: Int?
    @Environment(\.koreTerminalFont) private var font

    init(
        id: String,
        screen: KoreTerminalPaneScreen?,
        isActive: Bool,
        stickyModifiers: IOSStickyModifierState,
        reportsSize: Bool,
        minimumColsToReport: Int,
        onActivate: @escaping () -> Void
    ) {
        self.id = id
        self._screen = ObservedObject(wrappedValue: screen ?? Self.placeholderScreen(id))
        self.isActive = isActive
        self.stickyModifiers = stickyModifiers
        self.reportsSize = reportsSize
        self.minimumColsToReport = minimumColsToReport
        self.onActivate = onActivate
    }

    @MainActor private static func placeholderScreen(_ id: String) -> KoreTerminalPaneScreen {
        KoreTerminalPaneScreen.placeholder(blockID: id)
    }

    private var pane: KoreTerminalPaneState? { model.terminalPane(for: id) }

    private static let emptyGrid: KoreTerminalGrid = {
        var grid = KoreTerminalGrid(
            cols: 1,
            rows: 1,
            defaultForeground: KoreVTTheme.kore.foreground,
            defaultBackground: KoreVTTheme.kore.background
        )
        grid.cursor.visible = false
        return grid
    }()

    var body: some View {
        ZStack {
            KoreMetalTerminalView(
                grid: screen.grid ?? Self.emptyGrid,
                selection: screen.selection,
                isFocused: isActive,
                preedit: preedit,
                fontName: font.name,
                fontSize: font.size,
                drawsOpaqueBackground: true,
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
                pointer: pointer,
                stickyModifiers: stickyModifiers
            )
        }
        .overlay(alignment: .topTrailing) { TerminalStatusBadge(pane: pane) }
        .onChange(of: id) { _, _ in
            if let layout { reportSize(layout) }
            markedText = ""
            markedCaret = nil
        }
        .onChange(of: reportsSize) { _, nowReporting in
            if nowReporting, let layout {
                reportSize(layout)
            }
        }
        .overlay(alignment: .bottomTrailing) {
            if screen.scrollOffset > 0 {
                Button { model.scrollTerminalToBottom(blockID: id) } label: {
                    Label("Bottom (\(screen.scrollOffset))", systemImage: "arrow.down.to.line")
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

    private var preedit: KorePreedit? {
        guard !markedText.isEmpty, screen.scrollOffset == 0, let cursor = screen.grid?.cursor else { return nil }
        return KorePreedit(text: markedText, cursorCol: cursor.col, cursorRow: cursor.row, caret: markedCaret)
    }

    private var pointer: TerminalPointerConfig {
        let id = id
        let model = model
        return TerminalPointerConfig(
            cellSize: layout?.metrics.pointSize ?? CGSize(width: 8, height: 16),
            contentInset: KoreMetalTerminalView.contentInset,
            onActivate: onActivate,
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

    /// Reports the pane's real visible size only when this pane is permitted to report
    /// (e.g. visible in pager or readable in multi-pane layout) and meets the minimum column threshold.
    private func reportSize(_ layout: KoreTerminalLayout) {
        guard reportsSize,
              layout.cols >= minimumColsToReport,
              layout.rows >= 5 else {
            return
        }
        model.reportTerminalSize(
            blockID: id,
            cols: min(500, layout.cols),
            rows: min(200, layout.rows)
        )
    }
}
#endif
