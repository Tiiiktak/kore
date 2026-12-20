#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// iOS/iPadOS terminal pane renderer supporting per-window active selection (N8),
/// per-scene sticky Ctrl (N6), and controlled PTY size reporting (never reporting off-screen
/// pager panes or sizes narrower than the pane's real visible minimum).
struct IOSTerminalPaneView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.scenePhase) private var scenePhase
    let id: String
    let isActive: Bool
    let stickyModifiers: IOSStickyModifierState
    var reportsSize: Bool = true
    var minimumColsToReport: Int = 20
    let onActivate: () -> Void

    @State private var fallbackReporterToken = UUID()
    @State private var fallbackLastSize: (cols: Int, rows: Int)?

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
                    fallbackLastSize = (cols, rows)
                    reportFallbackSize(cols: cols, rows: rows, force: false)
                },
                onLoadScrollback: { model.loadScrollback(blockID: id) }
            )
            .onAppear {
                if reportsSize, let size = fallbackLastSize {
                    reportFallbackSize(cols: size.cols, rows: size.rows, force: true)
                }
            }
            .onDisappear {
                model.unregisterVisibleSizeReporter(fallbackReporterToken, for: id)
            }
            .onChange(of: id) { oldID, _ in
                model.unregisterVisibleSizeReporter(fallbackReporterToken, for: oldID)
                if reportsSize, let size = fallbackLastSize {
                    reportFallbackSize(cols: size.cols, rows: size.rows, force: true)
                }
            }
            .onChange(of: reportsSize) { _, nowReporting in
                if nowReporting {
                    if let size = fallbackLastSize {
                        reportFallbackSize(cols: size.cols, rows: size.rows, force: true)
                    }
                } else {
                    model.unregisterVisibleSizeReporter(fallbackReporterToken, for: id)
                }
            }
            .onChange(of: scenePhase) { _, newPhase in
                if newPhase == .active, reportsSize, let size = fallbackLastSize {
                    reportFallbackSize(cols: size.cols, rows: size.rows, force: true)
                }
            }
        }
    }

    /// Same visible-only and R3-2 multi-device sizing rule as `IOSTerminalMetalScreenView.reportSize`:
    /// an idle device does not reclaim its size after another client resizes the pane; it reclaims
    /// it on tap or when returning to the foreground.
    private func reportFallbackSize(cols: Int, rows: Int, force: Bool) {
        guard reportsSize, cols >= minimumColsToReport, rows >= 5 else {
            model.unregisterVisibleSizeReporter(fallbackReporterToken, for: id)
            return
        }
        model.registerVisibleSizeReporter(fallbackReporterToken, for: id)
        model.reportTerminalSize(blockID: id, cols: cols, rows: rows, force: force)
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
    @State private var hoveredLink: KoreHoveredLink?
    @State private var reporterToken = UUID()
    @Environment(\.koreTerminalFont) private var font
    @Environment(\.scenePhase) private var scenePhase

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
                hoveredLink: hoveredLink,
                isFocused: isActive,
                preedit: preedit,
                fontName: font.name,
                fontSize: font.size,
                drawsOpaqueBackground: true,
                onLayoutChange: { next in
                    layout = next
                    reportSize(next, force: false)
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
        .overlay(alignment: .topLeading) {
            if let badge = model.remoteHostBadge(for: id) {
                HStack(spacing: 4) {
                    Image(systemName: "globe")
                        .font(.system(size: 10, weight: .semibold))
                    Text(badge)
                        .font(.caption2.weight(.medium))
                        .lineLimit(1)
                }
                .foregroundStyle(.white.opacity(0.9))
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .koreGlassSurface(.regular, in: .capsule)
                .padding(8)
            }
        }
        .overlay {
            if !model.isBlockReachable(id) {
                VStack(spacing: 10) {
                    Image(systemName: "wifi.exclamationmark")
                        .font(.system(size: 28, weight: .light))
                        .foregroundStyle(.orange)
                    Text(model.remoteHostBadge(for: id).map { "\($0) Unreachable" } ?? "Host Unreachable")
                        .font(.headline)
                        .foregroundStyle(.white)
                    Text("Waiting for this remote daemon to reconnect.")
                        .font(.caption)
                        .foregroundStyle(.white.opacity(0.7))
                    Button("Retry") {
                        Task { await model.refresh() }
                    }
                    .koreGlassButton()
                }
                .padding(20)
                .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
            }
        }
        .overlay(alignment: .topTrailing) { TerminalStatusBadge(pane: pane) }
        .onAppear {
            if reportsSize, let layout {
                reportSize(layout, force: true)
            }
        }
        .onDisappear {
            model.unregisterVisibleSizeReporter(reporterToken, for: id)
        }
        .onChange(of: id) { oldID, _ in
            model.unregisterVisibleSizeReporter(reporterToken, for: oldID)
            if reportsSize, let layout {
                reportSize(layout, force: true)
            }
            markedText = ""
            markedCaret = nil
        }
        .onChange(of: reportsSize) { _, nowReporting in
            if nowReporting {
                if let layout {
                    reportSize(layout, force: true)
                }
            } else {
                model.unregisterVisibleSizeReporter(reporterToken, for: id)
            }
        }
        .onChange(of: scenePhase) { _, newPhase in
            if newPhase == .active, reportsSize, let layout {
                reportSize(layout, force: true)
            }
        }
        .overlay(alignment: .bottomTrailing) {
            if screen.scrollOffset > 0 {
                Button { model.scrollTerminalToBottom(blockID: id) } label: {
                    Label("Bottom (\(screen.scrollOffset))", systemImage: "arrow.down.to.line")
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
            onActivate: {
                // R3-2 multi-device sizing rule: an idle device does not proactively reclaim its
                // size after another client resizes the pane; it reclaims it here on tap/long-press
                // (when the daemon's viewport differs) or on foreground (`scenePhase == .active`).
                if reportsSize, let layout {
                    let targetCols = min(500, layout.cols)
                    let targetRows = min(200, layout.rows)
                    let viewport = model.terminalPane(for: id)?.viewport
                    if viewport == nil || viewport?.cols != targetCols || viewport?.rows != targetRows {
                        reportSize(layout, force: true)
                    }
                }
                onActivate()
            },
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
                IOSWorkspaceActions.shared.adjustPinchFontSize(by: delta)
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

    /// Reports the pane's real visible size only when this pane is permitted to report
    /// (e.g. visible in pager or readable in multi-pane layout) and meets the minimum column threshold.
    /// Releases the cached size if the pane is hidden or falls below its visible minimum.
    ///
    /// R3-2 multi-device sizing rule: an idle device does not reclaim its size after another client
    /// resizes the pane; it reclaims it on tap/long-press (`onActivate`) or when returning to the
    /// foreground (`scenePhase == .active`), or when pane visibility/identity changes.
    private func reportSize(_ layout: KoreTerminalLayout, force: Bool) {
        guard reportsSize,
              layout.cols >= minimumColsToReport,
              layout.rows >= 5 else {
            model.unregisterVisibleSizeReporter(reporterToken, for: id)
            return
        }
        model.registerVisibleSizeReporter(reporterToken, for: id)
        model.reportTerminalSize(
            blockID: id,
            cols: min(500, layout.cols),
            rows: min(200, layout.rows),
            force: force
        )
    }
}
#endif
