import SwiftUI
import KoreProtocol

/// SwiftUI wrapper around the Metal terminal renderer.
///
/// The caller owns the grid. `onLayoutChange` reports cell metrics and how
/// many columns/rows fit the current view size, which is what a VT engine
/// needs to send a resize to the PTY. It runs asynchronously on the main
/// queue (see `KoreTerminalMTKView.onLayoutChange`), so it may set `@State`
/// even though `apply(to:)` runs inside `updateNSView`/`updateUIView`.
struct KoreMetalTerminalView {
    var grid: KoreTerminalGrid
    var selection: KoreGridSelection? = nil
    var isFocused: Bool = true
    var fontName: String? = nil
    var fontSize: CGFloat = 13
    var theme: KoreRenderTheme = .standard
    var onLayoutChange: ((KoreTerminalLayout) -> Void)? = nil

    fileprivate func makeTerminalView() -> KoreTerminalMTKView? {
        let view = KoreTerminalMTKView(fontName: fontName, fontSize: fontSize)
        view.map(apply)
        return view
    }

    fileprivate func apply(to view: KoreTerminalMTKView) {
        view.onLayoutChange = onLayoutChange
        view.fontName = fontName
        view.fontSize = fontSize
        if view.theme != theme { view.theme = theme }
        view.isTerminalFocused = isFocused
        view.selection = selection
        if view.grid != grid { view.grid = grid }
    }
}

#if os(macOS)
extension KoreMetalTerminalView: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView {
        makeTerminalView() ?? NSHostingView(rootView: MetalUnavailableView())
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        guard let view = nsView as? KoreTerminalMTKView else { return }
        apply(to: view)
    }
}
#else
extension KoreMetalTerminalView: UIViewRepresentable {
    func makeUIView(context: Context) -> UIView {
        makeTerminalView() ?? UIHostingController(rootView: MetalUnavailableView()).view
    }

    func updateUIView(_ uiView: UIView, context: Context) {
        guard let view = uiView as? KoreTerminalMTKView else { return }
        apply(to: view)
    }
}
#endif

private struct MetalUnavailableView: View {
    var body: some View {
        Text("Metal is not available on this device.")
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

/// Renderer demo that needs no server: a sample grid sized to the view,
/// with font size, focus and selection controls.
///
/// Launch the app with `-KoreMetalDemo YES` to show it instead of the
/// workspace, or open the preview below.
struct KoreMetalTerminalDemoView: View {
    @State private var fontSize: CGFloat = 13
    @State private var focused = true
    @State private var showSelection = false
    @State private var cursorShape: KoreCursorShape = .block
    @State private var blinking = false
    @State private var layout: KoreTerminalLayout?

    private var grid: KoreTerminalGrid {
        let cols = max(20, layout?.cols ?? 80)
        let rows = max(12, layout?.rows ?? 24)
        var grid = KoreSampleGrid.make(cols: cols, rows: rows)
        grid.cursor.shape = cursorShape
        grid.cursor.blinking = blinking
        return grid
    }

    private var selection: KoreGridSelection? {
        guard showSelection else { return nil }
        return KoreGridSelection(start: KoreGridPoint(row: 1, col: 5), end: KoreGridPoint(row: 3, col: 9))
    }

    var body: some View {
        VStack(spacing: 0) {
            controls
                .padding(8)
            Divider()
            KoreMetalTerminalView(
                grid: grid,
                selection: selection,
                isFocused: focused,
                fontSize: fontSize,
                onLayoutChange: { layout = $0 }
            )
        }
    }

    private var controls: some View {
        HStack(spacing: 12) {
            Stepper("Font \(Int(fontSize))pt", value: $fontSize, in: 8...32)
                .fixedSize()
            Picker("Cursor", selection: $cursorShape) {
                Text("Block").tag(KoreCursorShape.block)
                Text("Underline").tag(KoreCursorShape.underline)
                Text("Bar").tag(KoreCursorShape.bar)
            }
            .pickerStyle(.segmented)
            .fixedSize()
            Toggle("Focused", isOn: $focused)
            Toggle("Blink", isOn: $blinking)
            Toggle("Selection", isOn: $showSelection)
            Spacer()
            if let layout {
                Text("\(layout.cols)x\(layout.rows) cells, \(Int(layout.metrics.cellWidth))x\(Int(layout.metrics.cellHeight))px @\(String(format: "%.0f", layout.metrics.scale))x")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
        }
        .toggleStyle(.button)
    }
}

#Preview("Metal terminal") {
    KoreMetalTerminalDemoView()
        .frame(width: 900, height: 520)
}
