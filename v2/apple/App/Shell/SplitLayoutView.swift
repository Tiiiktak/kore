#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign
import KoreProtocol

/// Draws one window of the v2.1 object model: the tiled layer's panes as
/// cards separated by gutters, floating layers back to front over it, a
/// zoomed pane over the whole window, and a draggable divider on each
/// split. Geometry comes from `KoreWindowLayout`, which follows Rex's
/// drawing rules for `session.view`. Every visible pane streams live;
/// focus only moves the keyboard and the border.
struct WindowLayoutView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.korePaneDensity) private var density
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.displayScale) private var displayScale
    let window: KoreWindowView
    /// A divider being dragged: its split and the ratio shown meanwhile.
    @State private var drag: (splitID: String, ratio: Double)?
    /// Where a pane dragged by its Move handle would land.
    @State private var drop: PaneDropTarget?
    /// Floating layer bounds preview during interactive drag-move or 8-edge resize.
    @State private var floatingPreview: (layerID: String, bounds: KoreRect)?
    /// The initial bounds of a floating layer when a drag/resize started.
    @State private var floatingStartBounds: [String: KoreRect] = [:]

    /// Rex's divider hit band: an AXSplitter 16 pt wide over a 7 pt gutter.
    static let dividerHitWidth: CGFloat = 16

    var body: some View {
        GeometryReader { geometry in
            let gutter = ShellMetrics.gutter(density)
            // Lay out on a canvas one gutter larger, then inset every card
            // by half a gutter: outer edges stay flush with the content
            // area and neighbours get a full gutter between them.
            let canvas = CGSize(width: geometry.size.width + gutter, height: geometry.size.height + gutter)
            let withSplit = drag.map { WindowRatio.apply($0.ratio, toSplit: $0.splitID, in: window) } ?? window
            let shown = floatingPreview.map { WindowFloatingBounds.apply($0.bounds, toLayer: $0.layerID, in: withSplit) } ?? withSplit
            let layout = KoreWindowLayout(window: shown, size: canvas, dividerThickness: Self.dividerHitWidth, scale: displayScale)
            let minimizedLayers = window.layers.filter { $0.kind == .floating && $0.isMinimized }
            let topLeftBlockID: String? = layout.zoomedBlockID
                ?? layout.blocks.first(where: { $0.layerKind == .tiled && $0.frame.minX < 2 && $0.frame.minY < 2 })?.blockID
                ?? layout.blocks.first(where: { $0.layerKind == .tiled })?.blockID
            ZStack(alignment: .topLeading) {
                ForEach(layout.blocks, id: \.blockID) { item in
                    let frame = item.frame.insetBy(dx: gutter / 2, dy: gutter / 2)
                    PaneCardView(id: item.blockID, reservesTitlebarLeading: item.blockID == topLeftBlockID)
                        .frame(width: max(0, frame.width), height: max(0, frame.height))
                        .overlay { dropHighlight(for: item.blockID) }
                        .shadow(color: item.layerKind == .floating ? .black.opacity(0.24) : .clear, radius: 18, y: 7)
                        .position(x: frame.midX - gutter / 2, y: frame.midY - gutter / 2)
                        .zIndex(Double(item.layerIndex) + (item.isZoomed ? 1000 : 0))
                }
                if layout.zoomedBlockID == nil {
                    ForEach(layout.layers.filter { $0.kind == .floating }, id: \.layerID) { layerFrame in
                        let frame = layerFrame.frame.insetBy(dx: gutter / 2, dy: gutter / 2)
                        FloatingResizeOverlay(
                            layerID: layerFrame.layerID,
                            onChange: { edge, delta in
                                updateFloatingResize(layerID: layerFrame.layerID, edge: edge, delta: delta, canvas: canvas)
                            },
                            onEnd: { edge, delta in
                                commitFloatingResize(layerID: layerFrame.layerID, edge: edge, delta: delta, canvas: canvas)
                            }
                        )
                        .frame(width: max(0, frame.width), height: max(0, frame.height))
                        .position(x: frame.midX - gutter / 2, y: frame.midY - gutter / 2)
                        .zIndex(Double(layerFrame.layerIndex) + 0.75)
                    }
                }
                ForEach(layout.dividers, id: \.splitID) { divider in
                    let frame = divider.frame.offsetBy(dx: -gutter / 2, dy: -gutter / 2)
                    SplitDivider(direction: divider.direction, ratio: divider.ratio,
                                 label: dividerLabel(divider.splitID),
                                 center: CGPoint(x: divider.frame.midX, y: divider.frame.midY),
                                 onDrag: { point in drag = (divider.splitID, divider.ratio(at: point)) },
                                 onEnd: {
                                     guard let final = drag, final.splitID == divider.splitID else { return }
                                     Task {
                                         await model.resizeSplit(id: final.splitID, ratio: final.ratio)
                                         drag = nil
                                     }
                                 })
                        .frame(width: frame.width, height: frame.height)
                        .position(x: frame.midX, y: frame.midY)
                        .zIndex(Double(divider.layerIndex) + 0.5)
                }
            }
            .frame(width: geometry.size.width, height: geometry.size.height, alignment: .topLeading)
            .animation(
                (drag == nil && floatingPreview == nil && !reduceMotion)
                    ? .spring(response: 0.28, dampingFraction: 0.86)
                    : nil,
                value: window.zoomedBlockID
            )
            .animation(
                (drag == nil && floatingPreview == nil && !reduceMotion)
                    ? .spring(response: 0.28, dampingFraction: 0.86)
                    : nil,
                value: window.layers.map { "\($0.layerID):\($0.kind):\($0.state)" }
            )
            .overlay(alignment: .bottomTrailing) {
                if !minimizedLayers.isEmpty {
                    MinimizedFloatingDockTray(layers: minimizedLayers)
                        .padding(.trailing, 12)
                        .padding(.bottom, model.undoBanner != nil ? 58 : 12)
                        .animation(.spring(response: 0.28, dampingFraction: 0.86), value: model.undoBanner != nil)
                }
            }
            .coordinateSpace(name: PaneMoveDrop.space)
            .environment(\.paneMoveDrop, PaneMoveDrop(
                changed: { id, location in drop = target(for: id, at: location, in: layout, gutter: gutter) },
                ended: { id, location in
                    let target = target(for: id, at: location, in: layout, gutter: gutter)
                    drop = nil
                    guard let target else { return }
                    Task { await model.moveBlock(id, beside: target.blockID, direction: target.direction.rawValue) }
                }))
            .environment(\.floatingLayerDrag, FloatingLayerDrag(
                changed: { blockID, delta in
                    updateFloatingMove(blockID: blockID, delta: delta, canvas: canvas)
                },
                ended: { blockID, delta in
                    commitFloatingMove(blockID: blockID, delta: delta, canvas: canvas)
                }))
        }
    }

    private func baseBounds(for layerID: String) -> KoreRect? {
        if let start = floatingStartBounds[layerID] { return start }
        if let layer = window.layers.first(where: { $0.layerID == layerID }) {
            floatingStartBounds[layerID] = layer.bounds
            return layer.bounds
        }
        return nil
    }

    private func movedBounds(from start: KoreRect, delta: CGSize, canvas: CGSize) -> KoreRect {
        guard canvas.width > 1, canvas.height > 1 else { return start }
        let dx = Double(delta.width / canvas.width)
        let dy = Double(delta.height / canvas.height)
        let x = min(max(0, start.x + dx), max(0, 1 - start.w))
        let y = min(max(0, start.y + dy), max(0, 1 - start.h))
        return KoreRect(x: x, y: y, w: start.w, h: start.h)
    }

    private func resizedBounds(from start: KoreRect, edge: FloatingResizeEdge, delta: CGSize, canvas: CGSize) -> KoreRect {
        guard canvas.width > 1, canvas.height > 1 else { return start }
        let minW = 0.16
        let minH = 0.14
        let dx = Double(delta.width / canvas.width)
        let dy = Double(delta.height / canvas.height)
        var left = start.x
        var top = start.y
        var right = start.maxX
        var bottom = start.maxY
        if edge.contains(.west) { left = min(max(0, start.x + dx), right - minW) }
        if edge.contains(.east) { right = max(min(1, start.maxX + dx), left + minW) }
        if edge.contains(.north) { top = min(max(0, start.y + dy), bottom - minH) }
        if edge.contains(.south) { bottom = max(min(1, start.maxY + dy), top + minH) }
        return KoreRect(x: left, y: top, w: max(minW, right - left), h: max(minH, bottom - top))
    }

    private func updateFloatingMove(blockID: String, delta: CGSize, canvas: CGSize) {
        guard let layer = window.layers.first(where: { $0.kind == .floating && $0.layout?.contains(blockID) == true }),
              let start = baseBounds(for: layer.layerID) else { return }
        floatingPreview = (layer.layerID, movedBounds(from: start, delta: delta, canvas: canvas))
    }

    private func commitFloatingMove(blockID: String, delta: CGSize, canvas: CGSize) {
        guard let session = model.selectedSession,
              let layer = window.layers.first(where: { $0.kind == .floating && $0.layout?.contains(blockID) == true }),
              let start = baseBounds(for: layer.layerID) else {
            floatingPreview = nil
            floatingStartBounds.removeAll()
            return
        }
        let final = movedBounds(from: start, delta: delta, canvas: canvas)
        floatingStartBounds.removeValue(forKey: layer.layerID)
        Task {
            await model.setLayerBounds(session: session, layer: layer.layerID, bounds: final)
            if floatingPreview?.layerID == layer.layerID { floatingPreview = nil }
        }
    }

    private func updateFloatingResize(layerID: String, edge: FloatingResizeEdge, delta: CGSize, canvas: CGSize) {
        guard let start = baseBounds(for: layerID) else { return }
        floatingPreview = (layerID, resizedBounds(from: start, edge: edge, delta: delta, canvas: canvas))
    }

    private func commitFloatingResize(layerID: String, edge: FloatingResizeEdge, delta: CGSize, canvas: CGSize) {
        guard let session = model.selectedSession, let start = baseBounds(for: layerID) else {
            floatingPreview = nil
            floatingStartBounds.removeAll()
            return
        }
        let final = resizedBounds(from: start, edge: edge, delta: delta, canvas: canvas)
        floatingStartBounds.removeValue(forKey: layerID)
        Task {
            await model.setLayerBounds(session: session, layer: layerID, bounds: final)
            if floatingPreview?.layerID == layerID { floatingPreview = nil }
        }
    }

    /// The pane under `location` (other than the dragged one) and the side
    /// of it nearest the pointer.
    private func target(for id: String, at location: CGPoint, in layout: KoreWindowLayout, gutter: CGFloat) -> PaneDropTarget? {
        let point = CGPoint(x: location.x + gutter / 2, y: location.y + gutter / 2)
        guard layout.zoomedBlockID == nil,
              let item = layout.blocks.last(where: { $0.blockID != id && $0.frame.contains(point) }) else { return nil }
        let frame = item.frame
        let dx = (point.x - frame.midX) / max(frame.width, 1)
        let dy = (point.y - frame.midY) / max(frame.height, 1)
        let direction: KoreFocusDirection = abs(dx) >= abs(dy) ? (dx < 0 ? .left : .right) : (dy < 0 ? .up : .down)
        return PaneDropTarget(blockID: item.blockID, direction: direction)
    }

    @ViewBuilder private func dropHighlight(for blockID: String) -> some View {
        if let drop, drop.blockID == blockID {
            GeometryReader { proxy in
                let size = proxy.size
                let rect: CGRect = switch drop.direction {
                case .left: CGRect(x: 0, y: 0, width: size.width / 2, height: size.height)
                case .right: CGRect(x: size.width / 2, y: 0, width: size.width / 2, height: size.height)
                case .up: CGRect(x: 0, y: 0, width: size.width, height: size.height / 2)
                case .down: CGRect(x: 0, y: size.height / 2, width: size.width, height: size.height / 2)
                }
                RoundedRectangle(cornerRadius: density.paneRadius, style: .continuous)
                    .fill(Color.accentColor.opacity(0.14))
                    .frame(width: rect.width, height: rect.height)
                    .offset(x: rect.minX, y: rect.minY)
            }
            .allowsHitTesting(false)
        }
    }

    /// Rex: "Divider between <a> and <b>", the titles on either side.
    private func dividerLabel(_ splitID: String) -> String {
        for layer in window.layers {
            guard let root = layer.layout, let split = Self.split(splitID, in: root) else { continue }
            let before = Self.edgeLeaf(split.before, last: true).map { PaneTitle.headerTitle(model.block($0), fallback: $0) }
            let after = Self.edgeLeaf(split.after, last: false).map { PaneTitle.headerTitle(model.block($0), fallback: $0) }
            return "Divider between \(before ?? "pane") and \(after ?? "pane")"
        }
        return "Divider"
    }

    private static func split(_ id: String, in node: KoreViewLayoutNode) -> KoreViewSplit? {
        WorkspaceModel.split(id, in: node)
    }

    /// The leaf next to the divider: the last one before it, the first after it.
    private static func edgeLeaf(_ node: KoreViewLayoutNode, last: Bool) -> String? {
        if let id = node.blockID { return id }
        guard let split = node.split else { return nil }
        return last ? edgeLeaf(split.after, last: true) : edgeLeaf(split.before, last: false)
    }
}

private struct PaneDropTarget: Equatable {
    var blockID: String
    var direction: KoreFocusDirection
}

/// A divider's hit band: an AppKit view so it can be Rex's AXSplitter
/// (value = the split's ratio, description "Divider between <a> and <b>")
/// and own the resize cursor. Dragging moves it; Rex does nothing on a
/// double click, so neither does this.
private struct SplitDivider: NSViewRepresentable {
    let direction: KoreSplitDirection
    let ratio: Double
    let label: String
    /// The divider's centre in layout coordinates.
    let center: CGPoint
    /// Where the divider's centre is dragged to, in layout coordinates.
    let onDrag: (CGPoint) -> Void
    let onEnd: () -> Void

    func makeNSView(context: Context) -> DividerView { update(DividerView()) }
    func updateNSView(_ view: DividerView, context: Context) { _ = update(view) }

    private func update(_ view: DividerView) -> DividerView {
        if view.direction != direction { view.direction = direction; view.window?.invalidateCursorRects(for: view) }
        view.ratio = ratio
        view.label = label
        view.center = center
        view.onDrag = onDrag
        view.onEnd = onEnd
        return view
    }

    final class DividerView: NSView {
        var direction: KoreSplitDirection = .horizontal
        var ratio: Double = 0.5
        var label = "Divider"
        var center: CGPoint = .zero
        var onDrag: (CGPoint) -> Void = { _ in }
        var onEnd: () -> Void = {}
        /// The pointer and the divider's centre when the drag began: the
        /// divider moves while it is dragged, so offsets count from here.
        private var start: (pointer: NSPoint, center: CGPoint)?

        private var cursor: NSCursor { direction == .horizontal ? .resizeLeftRight : .resizeUpDown }

        override var mouseDownCanMoveWindow: Bool { false }
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        override func resetCursorRects() { addCursorRect(bounds, cursor: cursor) }

        override func updateTrackingAreas() {
            super.updateTrackingAreas()
            trackingAreas.forEach(removeTrackingArea)
            addTrackingArea(NSTrackingArea(rect: bounds, options: [.cursorUpdate, .activeInKeyWindow, .inVisibleRect], owner: self))
        }

        override func cursorUpdate(with event: NSEvent) { cursor.set() }

        override func mouseDown(with event: NSEvent) { start = (event.locationInWindow, center) }

        override func mouseDragged(with event: NSEvent) {
            guard let start else { return }
            let now = event.locationInWindow
            // Window coordinates grow upward; the layout's grow downward.
            onDrag(CGPoint(x: start.center.x + now.x - start.pointer.x, y: start.center.y + start.pointer.y - now.y))
        }

        override func mouseUp(with event: NSEvent) {
            guard start != nil else { return }
            start = nil
            onEnd()
        }

        // MARK: Accessibility (Rex: AXSplitter)

        override func isAccessibilityElement() -> Bool { true }
        override func accessibilityRole() -> NSAccessibility.Role? { .splitter }
        override func accessibilityLabel() -> String? { label }
        override func accessibilityValue() -> Any? { NSNumber(value: (ratio * 1000).rounded() / 1000) }
        override func accessibilityOrientation() -> NSAccessibilityOrientation {
            direction == .horizontal ? .vertical : .horizontal
        }
    }
}

/// Shows a split at another ratio while its divider is dragged: the
/// split's subtree gets fresh rects, as the server will compute them.
enum WindowRatio {
    static func apply(_ ratio: Double, toSplit splitID: String, in window: KoreWindowView) -> KoreWindowView {
        var window = window
        for index in window.layers.indices {
            if let layout = window.layers[index].layout {
                window.layers[index].layout = apply(ratio, toSplit: splitID, in: layout, rect: layout.rect)
            }
        }
        return window
    }

    private static func apply(_ ratio: Double, toSplit splitID: String, in node: KoreViewLayoutNode,
                              rect: KoreRect, found: Bool = false) -> KoreViewLayoutNode {
        var node = node
        node.rect = rect
        guard var split = node.split else { return node }
        if split.splitID == splitID { split.ratio = ratio }
        let (before, after) = rect.split(split.direction, ratio: split.ratio)
        split.before = apply(ratio, toSplit: splitID, in: split.before, rect: before)
        split.after = apply(ratio, toSplit: splitID, in: split.after, rect: after)
        node.split = split
        return node
    }
}

/// Applies live floating layer bounds preview into a `KoreWindowView`.
enum WindowFloatingBounds {
    static func apply(_ bounds: KoreRect, toLayer layerID: String, in window: KoreWindowView) -> KoreWindowView {
        var window = window
        for index in window.layers.indices where window.layers[index].layerID == layerID {
            window.layers[index].bounds = bounds
            if let layout = window.layers[index].layout {
                window.layers[index].layout = WorkspaceModel.reboundLayout(layout, to: bounds)
            }
        }
        return window
    }
}

struct FloatingResizeEdge: OptionSet, Hashable {
    let rawValue: Int
    static let north = FloatingResizeEdge(rawValue: 1 << 0)
    static let south = FloatingResizeEdge(rawValue: 1 << 1)
    static let west = FloatingResizeEdge(rawValue: 1 << 2)
    static let east = FloatingResizeEdge(rawValue: 1 << 3)
    static let northWest: FloatingResizeEdge = [.north, .west]
    static let northEast: FloatingResizeEdge = [.north, .east]
    static let southWest: FloatingResizeEdge = [.south, .west]
    static let southEast: FloatingResizeEdge = [.south, .east]
}

/// Transparent 8-edge/corner resize chrome positioned along the border of a
/// floating pane card; interior clicks pass straight through to the pane.
private struct FloatingResizeOverlay: View {
    let layerID: String
    let onChange: (FloatingResizeEdge, CGSize) -> Void
    let onEnd: (FloatingResizeEdge, CGSize) -> Void

    private let edgeThickness: CGFloat = 6
    private let cornerSize: CGFloat = 12
    /// Keep corner hit targets <= 3 pt inside the card so northEast never overlaps the pane Close (×) button.
    private let cornerInward: CGFloat = 3

    var body: some View {
        GeometryReader { proxy in
            let w = proxy.size.width
            let h = proxy.size.height
            let outward = cornerSize - cornerInward
            ZStack(alignment: .topLeading) {
                // Edges (leave corners clear for corner handles; extend mostly outside the border)
                handle(.north).frame(width: max(0, w - cornerInward * 2), height: edgeThickness)
                    .offset(x: cornerInward, y: -(edgeThickness - 2))
                handle(.south).frame(width: max(0, w - cornerInward * 2), height: edgeThickness)
                    .offset(x: cornerInward, y: h - 2)
                handle(.west).frame(width: edgeThickness, height: max(0, h - cornerInward * 2))
                    .offset(x: -(edgeThickness - 2), y: cornerInward)
                handle(.east).frame(width: edgeThickness, height: max(0, h - cornerInward * 2))
                    .offset(x: w - 2, y: cornerInward)

                // Corners (3 pt inward, 9 pt outward)
                handle(.northWest).frame(width: cornerSize, height: cornerSize)
                    .offset(x: -outward, y: -outward)
                handle(.northEast).frame(width: cornerSize, height: cornerSize)
                    .offset(x: w - cornerInward, y: -outward)
                handle(.southWest).frame(width: cornerSize, height: cornerSize)
                    .offset(x: -outward, y: h - cornerInward)
                handle(.southEast).frame(width: cornerSize, height: cornerSize)
                    .offset(x: w - cornerInward, y: h - cornerInward)
            }
        }
    }

    private func handle(_ edge: FloatingResizeEdge) -> some View {
        FloatingResizeHandle(layerID: layerID, edge: edge, onChange: onChange, onEnd: onEnd)
    }
}

private struct FloatingResizeHandle: NSViewRepresentable {
    let layerID: String
    let edge: FloatingResizeEdge
    let onChange: (FloatingResizeEdge, CGSize) -> Void
    let onEnd: (FloatingResizeEdge, CGSize) -> Void

    func makeNSView(context: Context) -> ResizeNSView { update(ResizeNSView()) }
    func updateNSView(_ view: ResizeNSView, context: Context) { _ = update(view) }

    private func update(_ view: ResizeNSView) -> ResizeNSView {
        view.layerID = layerID
        view.edge = edge
        view.onChange = onChange
        view.onEnd = onEnd
        return view
    }

    final class ResizeNSView: NSView {
        var layerID = ""
        var edge: FloatingResizeEdge = []
        var onChange: (FloatingResizeEdge, CGSize) -> Void = { _, _ in }
        var onEnd: (FloatingResizeEdge, CGSize) -> Void = { _, _ in }
        private var startPoint: NSPoint?

        override var mouseDownCanMoveWindow: Bool { false }
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

        private var cursor: NSCursor {
            let horiz = edge.contains(.west) || edge.contains(.east)
            let vert = edge.contains(.north) || edge.contains(.south)
            if horiz && vert { return .crosshair }
            return horiz ? .resizeLeftRight : .resizeUpDown
        }

        override func resetCursorRects() { addCursorRect(bounds, cursor: cursor) }

        override func updateTrackingAreas() {
            super.updateTrackingAreas()
            trackingAreas.forEach(removeTrackingArea)
            addTrackingArea(NSTrackingArea(rect: bounds, options: [.cursorUpdate, .activeInKeyWindow, .inVisibleRect], owner: self))
        }

        override func cursorUpdate(with event: NSEvent) { cursor.set() }

        override func mouseDown(with event: NSEvent) {
            startPoint = event.locationInWindow
            if let model = WorkspaceActions.shared.model, let session = model.selectedSession {
                Task { await model.raiseLayer(session: session, layer: layerID) }
            }
        }

        override func mouseDragged(with event: NSEvent) {
            guard let start = startPoint else { return }
            let delta = CGSize(width: event.locationInWindow.x - start.x,
                               height: start.y - event.locationInWindow.y)
            onChange(edge, delta)
        }

        override func mouseUp(with event: NSEvent) {
            guard let start = startPoint else { return }
            startPoint = nil
            let delta = CGSize(width: event.locationInWindow.x - start.x,
                               height: start.y - event.locationInWindow.y)
            onEnd(edge, delta)
        }
    }
}

/// Liquid Glass dock tray at bottom-right showing minimized floating panes.
/// Clicking any pill restores its floating layer and focuses it.
private struct MinimizedFloatingDockTray: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    let layers: [KoreLayerView]

    var body: some View {
        if style == .glass, !reduceTransparency, #available(macOS 26.0, *) {
            GlassEffectContainer(spacing: 8) {
                trayContent
            }
        } else {
            trayContent
        }
    }

    private var trayContent: some View {
        HStack(spacing: 6) {
            ForEach(layers, id: \.layerID) { layer in
                let firstBlockID = layer.layout?.blockIDs.first ?? layer.blocks.first?.blockID
                let blockInfo = firstBlockID.flatMap(model.block)
                let title = firstBlockID.map { PaneTitle.headerTitle(blockInfo, fallback: $0) } ?? "Floating Pane"
                Button {
                    guard let session = model.selectedSession else { return }
                    Task { await model.setLayerState(session: session, layer: layer.layerID, state: .normal, focus: true) }
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: PaneTitle.glyph(blockInfo))
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                        Text(title)
                            .font(.system(size: 12, weight: .medium))
                            .lineLimit(1)
                            .frame(maxWidth: 160)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Capsule())
                .shadow(color: .black.opacity(0.14), radius: 8, y: 2)
                .help(ShellL10n.tr("pane.restore_floating", title))
            }

            Button {
                Task { await model.newFloatingLayer() }
            } label: {
                Image(systemName: "plus")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .frame(width: 28, height: 28)
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .koreGlassSurface(.interactive(), in: Circle())
            .shadow(color: .black.opacity(0.14), radius: 8, y: 2)
            .help(ShellL10n.tr("pane.new_floating"))
        }
    }
}

#endif
