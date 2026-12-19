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
    @Environment(\.displayScale) private var displayScale
    let window: KoreWindowView
    /// A divider being dragged: its split and the ratio shown meanwhile.
    @State private var drag: (splitID: String, ratio: Double)?

    var body: some View {
        GeometryReader { geometry in
            let gutter = ShellMetrics.gutter(density)
            // Lay out on a canvas one gutter larger, then inset every card
            // by half a gutter: outer edges stay flush with the content
            // area and neighbours get a full gutter between them.
            let canvas = CGSize(width: geometry.size.width + gutter, height: geometry.size.height + gutter)
            let shown = drag.map { WindowRatio.apply($0.ratio, toSplit: $0.splitID, in: window) } ?? window
            let layout = KoreWindowLayout(window: shown, size: canvas, dividerThickness: gutter + 4, scale: displayScale)
            ZStack(alignment: .topLeading) {
                ForEach(layout.blocks, id: \.blockID) { item in
                    let frame = item.frame.insetBy(dx: gutter / 2, dy: gutter / 2)
                    PaneCardView(id: item.blockID)
                        .frame(width: max(0, frame.width), height: max(0, frame.height))
                        .shadow(color: item.layerKind == .floating ? .black.opacity(0.18) : .clear, radius: 14, y: 4)
                        .position(x: frame.midX - gutter / 2, y: frame.midY - gutter / 2)
                        .zIndex(Double(item.layerIndex) + (item.isZoomed ? 1000 : 0))
                }
                ForEach(layout.dividers, id: \.splitID) { divider in
                    let frame = divider.frame.offsetBy(dx: -gutter / 2, dy: -gutter / 2)
                    SplitDivider(direction: divider.direction)
                        .frame(width: frame.width, height: frame.height)
                        .position(x: frame.midX, y: frame.midY)
                        .zIndex(Double(divider.layerIndex) + 0.5)
                        .gesture(DragGesture(minimumDistance: 1, coordinateSpace: .named("window"))
                            .onChanged { value in
                                let point = CGPoint(x: value.location.x + gutter / 2, y: value.location.y + gutter / 2)
                                drag = (divider.splitID, divider.ratio(at: point))
                            }
                            .onEnded { _ in
                                guard let final = drag, final.splitID == divider.splitID else { return }
                                Task {
                                    await model.resizeSplit(id: final.splitID, ratio: final.ratio)
                                    drag = nil
                                }
                            })
                        .onTapGesture(count: 2) { Task { await model.resizeSplit(id: divider.splitID, ratio: 0.5) } }
                }
            }
            .frame(width: geometry.size.width, height: geometry.size.height, alignment: .topLeading)
            .coordinateSpace(name: "window")
        }
    }
}

/// A divider's hit band, with the resize cursor.
private struct SplitDivider: View {
    let direction: KoreSplitDirection
    @State private var hovering = false

    var body: some View {
        Rectangle()
            .fill(Color.clear)
            .contentShape(Rectangle())
            .onHover { inside in
                guard inside != hovering else { return }
                hovering = inside
                if inside { (direction == .horizontal ? NSCursor.resizeLeftRight : NSCursor.resizeUpDown).push() } else { NSCursor.pop() }
            }
            .accessibilityElement()
            .accessibilityLabel(Text("Split Divider"))
            .accessibilityAddTraits(.allowsDirectInteraction)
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

/// Pure helpers over the v2.0 split tree.
enum SplitTree {
    /// Leaves in layout order (left to right, top to bottom).
    static func leaves(_ node: KoreLayoutNode) -> [String] {
        switch node {
        case .leaf(let id): return [id]
        case let .split(_, _, _, a, b): return leaves(a) + leaves(b)
        case .unknown: return []
        }
    }
}
#endif
