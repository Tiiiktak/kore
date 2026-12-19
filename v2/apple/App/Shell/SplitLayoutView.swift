#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign
import KoreProtocol

/// Draws a session's split tree as pane cards separated by gutters, with
/// a draggable divider in each gutter. Every visible pane streams live;
/// focus only moves the keyboard and the border.
struct SplitLayoutView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.korePaneDensity) private var density
    let node: KoreLayoutNode

    var body: some View {
        if let pruned = SplitTree.prune(node, keeping: { model.block($0) != nil }) {
            SplitNodeView(node: pruned, gutter: ShellMetrics.gutter(density))
        }
    }
}

private struct SplitNodeView: View {
    let node: KoreLayoutNode
    let gutter: CGFloat

    var body: some View {
        switch node {
        case .leaf(let id):
            PaneCardView(id: id)
        case let .split(id, direction, ratio, a, b):
            SplitPairView(splitID: id, axis: SplitTree.axis(direction), ratio: ratio, gutter: gutter,
                          first: SplitNodeView(node: a, gutter: gutter),
                          second: SplitNodeView(node: b, gutter: gutter))
        case .unknown(let type, _):
            ContentUnavailableView("Unknown Layout", systemImage: "questionmark.square", description: Text(type))
        }
    }
}

private struct SplitPairView<First: View, Second: View>: View {
    @EnvironmentObject private var model: WorkspaceModel
    let splitID: String
    let axis: Axis
    let ratio: Double
    let gutter: CGFloat
    let first: First
    let second: Second
    /// The ratio while a drag is in flight; the server's value otherwise.
    @State private var dragRatio: Double?

    var body: some View {
        GeometryReader { geometry in
            let total = axis == .horizontal ? geometry.size.width : geometry.size.height
            let usable = max(0, total - gutter)
            let shown = SplitTree.clamp(dragRatio ?? ratio)
            let firstLength = (usable * shown).rounded()
            let layout = axis == .horizontal ? AnyLayout(HStackLayout(spacing: 0)) : AnyLayout(VStackLayout(spacing: 0))
            layout {
                first.frame(width: axis == .horizontal ? firstLength : nil,
                            height: axis == .vertical ? firstLength : nil)
                SplitDivider(axis: axis, thickness: gutter)
                    .gesture(DragGesture(minimumDistance: 1, coordinateSpace: .named(splitID))
                        .onChanged { value in
                            let position = axis == .horizontal ? value.location.x : value.location.y
                            dragRatio = SplitTree.clamp(Double((position - gutter / 2) / max(1, usable)))
                        }
                        .onEnded { _ in
                            guard let final = dragRatio else { return }
                            Task {
                                await model.resizeSplit(id: splitID, ratio: final)
                                dragRatio = nil
                            }
                        })
                    .onTapGesture(count: 2) { Task { await model.resizeSplit(id: splitID, ratio: 0.5) } }
                second
            }
            .coordinateSpace(name: splitID)
        }
    }
}

/// A gutter that shows the resize cursor and can be dragged.
private struct SplitDivider: View {
    let axis: Axis
    let thickness: CGFloat
    @State private var hovering = false

    var body: some View {
        Rectangle()
            .fill(Color.clear)
            .frame(width: axis == .horizontal ? thickness : nil, height: axis == .vertical ? thickness : nil)
            .contentShape(Rectangle())
            .onHover { inside in
                guard inside != hovering else { return }
                hovering = inside
                if inside { (axis == .horizontal ? NSCursor.resizeLeftRight : NSCursor.resizeUpDown).push() } else { NSCursor.pop() }
            }
            .accessibilityElement()
            .accessibilityLabel(Text("Split Divider"))
    }
}

/// Pure helpers over the v2.0 split tree.
enum SplitTree {
    /// v2.0 split directions: "row" lays children side by side, "col"
    /// stacks them.
    static func axis(_ direction: String) -> Axis { direction == "col" ? .vertical : .horizontal }

    /// The daemon clamps ratios to [0.05, 0.95]; the view does the same.
    static func clamp(_ ratio: Double) -> Double { min(max(ratio, 0.05), 0.95) }

    /// Drops leaves that fail `keep`, collapsing splits left with one child.
    static func prune(_ node: KoreLayoutNode, keeping keep: (String) -> Bool) -> KoreLayoutNode? {
        switch node {
        case .leaf(let id):
            return keep(id) ? node : nil
        case let .split(id, direction, ratio, a, b):
            switch (prune(a, keeping: keep), prune(b, keeping: keep)) {
            case let (pa?, pb?): return .split(id: id, direction: direction, ratio: ratio, a: pa, b: pb)
            case let (pa?, nil): return pa
            case let (nil, pb?): return pb
            case (nil, nil): return nil
            }
        case .unknown:
            return node
        }
    }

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
