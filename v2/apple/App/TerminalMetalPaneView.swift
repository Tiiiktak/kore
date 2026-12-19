import SwiftUI
import KoreProtocol
import KoreTerminalCore

/// A live pane drawn by the Metal renderer from the pane's VT engine grid.
///
/// The view reports how many cells fit (from the renderer's cell metrics)
/// so the PTY can be resized to match, and covers itself with the input
/// view for keyboard input, mouse reporting, selection and scrolling.
struct TerminalMetalPaneView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String
    @State private var layout: KoreTerminalLayout?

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
                grid: pane?.grid ?? Self.emptyGrid,
                selection: pane?.selection,
                isFocused: isActive,
                onLayoutChange: { next in
                    layout = next
                    reportSize(next)
                }
            )
            if pane?.grid == nil {
                placeholder
            }
        }
        .overlay {
            TerminalInputBridge(
                isActive: isActive,
                modeBits: pane?.viewport.modeBits ?? 0,
                onInput: { bytes in model.sendTerminalInput(blockID: id, bytes: bytes) },
                pointer: pointer
            )
        }
        .overlay(alignment: .topTrailing) { TerminalStatusBadge(pane: pane) }
        // SwiftUI may reuse this view (and its Metal view) for another
        // block; that block needs the size too.
        .onChange(of: id) { _, _ in
            if let layout { reportSize(layout) }
        }
        .overlay(alignment: .bottomTrailing) {
            if let offset = pane?.scrollOffset, offset > 0 {
                Button { model.scrollTerminalToBottom(blockID: id) } label: {
                    Label("回到底部（\(offset) 行）", systemImage: "arrow.down.to.line")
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

    private var pointer: TerminalPointerConfig {
        let id = id
        let model = model
        return TerminalPointerConfig(
            cellSize: layout?.metrics.pointSize ?? CGSize(width: 8, height: 16),
            contentInset: KoreMetalTerminalView.contentInset,
            onActivate: { if model.selectedBlock != id { model.select(block: id) } },
            onScroll: { model.scrollTerminal(blockID: id, lines: $0) },
            onSelectionBegin: { model.beginTerminalSelection(blockID: id, at: $0, rectangular: $1) },
            onSelectionExtend: { model.extendTerminalSelection(blockID: id, to: $0) },
            onSelectionClear: { model.clearTerminalSelection(blockID: id) },
            selectedText: { model.terminalSelectedText(blockID: id) },
            canScroll: { model.terminalCanScroll(blockID: id) }
        )
    }

    private var placeholder: some View {
        VStack(spacing: 8) {
            Image(systemName: "terminal")
                .font(.title2)
            Text(pane?.started == true ? "正在等待终端输出" : "正在连接终端")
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
