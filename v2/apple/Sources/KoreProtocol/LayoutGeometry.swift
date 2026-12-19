import CoreGraphics
import Foundation

// Drawing and focus rules for a v2.1 window (rex-api/session.view.txt,
// rex-api/session.focus_direction.txt, rex-api/session.focus_next_pane.txt,
// rex-api/session.focus_previous_pane.txt). Pure functions of a
// `KoreWindowView`; nothing here talks to the daemon.

// MARK: - Layout geometry

/// Where one block is drawn.
public struct KoreBlockFrame: Equatable, Sendable {
    public var blockID: String
    public var layerID: String
    /// Index of the block's layer in `KoreWindowView.layers` (0 is the back).
    public var layerIndex: Int
    public var layerKind: KoreLayerKind
    /// The block's layout rect as window fractions, whether or not it is zoomed.
    public var rect: KoreRect
    /// Where to draw it, in the coordinates of the size passed in.
    public var frame: CGRect
    /// The block is zoomed and `frame` is the whole window.
    public var isZoomed: Bool
}

/// A visible layer, for drawing floating-layer chrome (shadow, border).
public struct KoreLayerFrame: Equatable, Sendable {
    public var layerID: String
    public var layerIndex: Int
    public var kind: KoreLayerKind
    public var frame: CGRect
}

/// The boundary between a split's `before` and `after` children, for drag-resize.
public struct KoreDividerFrame: Equatable, Sendable {
    public var splitID: String
    public var layerID: String
    public var layerIndex: Int
    public var direction: KoreSplitDirection
    public var ratio: Double
    /// The hit area: a band `dividerThickness` wide centred on the boundary,
    /// spanning the split's full extent across the boundary.
    public var frame: CGRect
    /// The frame of the split node being divided.
    public var splitFrame: CGRect

    /// The ratio a drag to `point` asks for (`session.resize_pane`), kept
    /// within `[minimum, 1 - minimum]`. Rex rejects ratios outside (0, 1)
    /// (rex-api/session.resize_pane.txt).
    public func ratio(at point: CGPoint, minimum: Double = 0.05) -> Double {
        let raw: Double
        switch direction {
        case .horizontal: raw = splitFrame.width > 0 ? Double((point.x - splitFrame.minX) / splitFrame.width) : ratio
        case .vertical: raw = splitFrame.height > 0 ? Double((point.y - splitFrame.minY) / splitFrame.height) : ratio
        }
        let lo = min(max(minimum, .ulpOfOne), 0.5)
        return min(max(raw, lo), 1 - lo)
    }
}

/// A window laid out at a size: what to draw, back to front.
///
/// Rules (rex-api/session.view.txt):
/// - Layers are drawn in `layers` order, back to front; the first is the tiled layer.
/// - A `minimized` layer is not drawn ("don't draw it, though its blocks keep running").
/// - Node `rect`s are window fractions, so a floating layer's blocks are
///   placed by their rects, inside the layer's `bounds`.
/// - `tiled_zoomed_block_id`: "Draw it over the whole window, behind the
///   floating layers." The tiled layer then shows only that block and no dividers.
/// - `zoomed_block_id`: "If it equals tiled_zoomed_block_id, draw it as that
///   field says. Otherwise ... draw it over the whole window, in front of
///   every layer." It is drawn last, at full size, and not again at its
///   layout position; every block it covers stays in `blocks`, but no
///   dividers are offered, since the zoom covers them all.
/// - "Layouts keep their normal sizes": `rect` is always the layout rect.
public struct KoreWindowLayout: Equatable, Sendable {
    public var size: CGSize
    /// Blocks in draw order, back to front.
    public var blocks: [KoreBlockFrame]
    /// Visible layers, back to front.
    public var layers: [KoreLayerFrame]
    /// Dividers of the visible layouts, in layer order then layout order.
    public var dividers: [KoreDividerFrame]
    /// The block drawn over the whole window, if any: the floating zoom if
    /// one is drawn, else the tiled zoom.
    public var zoomedBlockID: String?

    /// - Parameters:
    ///   - size: the window's content size.
    ///   - dividerThickness: width of each divider's hit band.
    ///   - scale: edges snap to multiples of `1 / scale` (pass the display
    ///     scale for pixel-exact edges), so neighbours share an edge with no
    ///     gap or overlap. Pass 0 to skip snapping.
    public init(window: KoreWindowView, size: CGSize, dividerThickness: CGFloat = 6, scale: CGFloat = 1) {
        self.size = size
        func snap(_ v: Double, _ extent: CGFloat) -> CGFloat {
            let p = CGFloat(v) * extent
            return scale > 0 ? (p * scale).rounded() / scale : p
        }
        func frame(_ r: KoreRect) -> CGRect {
            let x0 = snap(r.x, size.width), x1 = snap(r.maxX, size.width)
            let y0 = snap(r.y, size.height), y1 = snap(r.maxY, size.height)
            return CGRect(x: x0, y: y0, width: max(0, x1 - x0), height: max(0, y1 - y0))
        }
        let whole = CGRect(origin: .zero, size: size)

        let tiledZoom = window.tiledZoomedBlockID.flatMap { id in
            window.layers.contains { $0.kind == .tiled && !$0.isMinimized && $0.layout?.contains(id) == true } ? id : nil
        }
        let frontZoom = window.zoomedBlockID.flatMap { id in
            id != tiledZoom && window.layers.contains { !$0.isMinimized && $0.layout?.contains(id) == true } ? id : nil
        }

        var blocks: [KoreBlockFrame] = [], layers: [KoreLayerFrame] = [], dividers: [KoreDividerFrame] = []
        var front: KoreBlockFrame?
        for (index, layer) in window.layers.enumerated() where !layer.isMinimized {
            guard let root = layer.layout else { continue }
            layers.append(KoreLayerFrame(layerID: layer.layerID, layerIndex: index, kind: layer.kind, frame: frame(layer.bounds)))
            if layer.kind == .tiled, let zoom = tiledZoom, root.contains(zoom) {
                let rect = Self.rect(of: zoom, in: root) ?? .full
                blocks.append(KoreBlockFrame(blockID: zoom, layerID: layer.layerID, layerIndex: index, layerKind: layer.kind, rect: rect, frame: whole, isZoomed: true))
                continue
            }
            func walk(_ node: KoreViewLayoutNode) {
                if let id = node.blockID {
                    let item = KoreBlockFrame(blockID: id, layerID: layer.layerID, layerIndex: index, layerKind: layer.kind, rect: node.rect, frame: frame(node.rect), isZoomed: false)
                    if id == frontZoom {
                        var zoomed = item; zoomed.frame = whole; zoomed.isZoomed = true
                        front = zoomed
                    } else {
                        blocks.append(item)
                    }
                }
                guard let split = node.split else { return }
                let parent = frame(node.rect)
                let t = max(0, dividerThickness)
                let divider: CGRect
                switch split.direction {
                case .horizontal:
                    let b = snap(split.before.rect.maxX, size.width)
                    divider = CGRect(x: b - t / 2, y: parent.minY, width: t, height: parent.height)
                case .vertical:
                    let b = snap(split.before.rect.maxY, size.height)
                    divider = CGRect(x: parent.minX, y: b - t / 2, width: parent.width, height: t)
                }
                dividers.append(KoreDividerFrame(splitID: split.splitID, layerID: layer.layerID, layerIndex: index, direction: split.direction, ratio: split.ratio, frame: divider, splitFrame: parent))
                walk(split.before)
                walk(split.after)
            }
            walk(root)
        }
        if let front {
            blocks.append(front)
            dividers = []
        }
        self.blocks = blocks
        self.layers = layers
        self.dividers = dividers
        self.zoomedBlockID = front?.blockID ?? tiledZoom
    }

    /// Where a block is drawn, if it is drawn.
    public func frame(of blockID: String) -> CGRect? {
        blocks.last { $0.blockID == blockID }?.frame
    }

    /// The front-most block drawn at `point`, for click-to-focus.
    public func block(at point: CGPoint) -> KoreBlockFrame? {
        blocks.last { $0.frame.contains(point) }
    }

    /// The divider at `point`, unless a block of a layer in front of the
    /// divider's layer covers it.
    public func divider(at point: CGPoint) -> KoreDividerFrame? {
        let coveringLayer = block(at: point)?.layerIndex ?? -1
        return dividers.last { $0.frame.contains(point) && $0.layerIndex >= coveringLayer }
    }

    static func rect(of blockID: String, in node: KoreViewLayoutNode) -> KoreRect? {
        if node.blockID == blockID { return node.rect }
        guard let s = node.split else { return nil }
        return rect(of: blockID, in: s.before) ?? rect(of: blockID, in: s.after)
    }
}

// MARK: - Focus navigation

/// Client-side focus rules, matching what the server does for
/// `session.focus_next_pane`, `session.focus_previous_pane`, and
/// `session.focus_direction`. Each returns the block focus moves to, or nil
/// when "focus doesn't change" (the call still succeeds on the server).
public enum KoreFocusNavigation {
    /// Blocks focus can move to, in layout order: "the window's layout first,
    /// reading each split's `before` side ahead of its `after` side, then each
    /// floating layer from back to front" (rex-api/session.focus_next_pane.txt).
    /// Minimized layers are left out: focus is never in one (Rust
    /// `check_invariants`).
    public static func paneOrder(_ window: KoreWindowView) -> [String] {
        window.layers.filter { !$0.isMinimized }.flatMap { $0.layout?.blockIDs ?? [] }
    }

    /// `session.focus_next_pane`. `wrap` defaults to false: "Whether to go
    /// from the last block back to the first" (rex-api/session.focus_next_pane.txt).
    public static func nextPane(in window: KoreWindowView, wrap: Bool = false) -> String? {
        step(window, by: 1, wrap: wrap)
    }

    /// `session.focus_previous_pane`, the mirror of `nextPane`.
    public static func previousPane(in window: KoreWindowView, wrap: Bool = false) -> String? {
        step(window, by: -1, wrap: wrap)
    }

    private static func step(_ window: KoreWindowView, by delta: Int, wrap: Bool) -> String? {
        let order = paneOrder(window)
        guard !order.isEmpty else { return nil }
        guard let current = window.focusedBlockID, let i = order.firstIndex(of: current) else {
            // No focus to start from: enter at the near end.
            return delta > 0 ? order.first : order.last
        }
        var j = i + delta
        if !order.indices.contains(j) {
            guard wrap else { return nil }
            j = (j + order.count) % order.count
        }
        return order[j] == current ? nil : order[j]
    }

    /// Tolerance for comparing fractions, as in the v2.0 daemon's `find_neighbor`.
    static let epsilon = 1e-5

    /// `session.focus_direction`: the nearest block to the left, right,
    /// above, or below the focused block.
    ///
    /// From rex-api/session.focus_direction.txt: the search starts at the
    /// focused block, covers every block in the window, floating layers
    /// included, "by where each appears on screen", and "When two blocks are
    /// equally close, the one in front wins". `wrap` (default false)
    /// continues "from the opposite edge when no block lies that way".
    ///
    /// Rex doesn't define "lies that way" or "close"; Kore's choice, the
    /// v2.0 daemon's `find_neighbor` (layout_tree.rs) plus Rex's front-wins tie-break:
    /// 1. A candidate lies in the direction when its rect starts at or past
    ///    the focused rect's edge on that side (so overlapping floating
    ///    blocks never count as neighbours of the block they cover).
    /// 2. Prefer a candidate that overlaps the focused rect on the other axis.
    /// 3. Then the smallest gap between the two edges.
    /// 4. Then the smallest distance between centres on the other axis.
    /// 5. Equally close: the one in the front-most layer wins (Rex).
    /// 6. Still tied: the earlier one in layout order.
    /// Positions are layout rects of non-minimized layers; a zoom is ignored,
    /// since moving focus ends it (rex-api/session.focus_block.txt). Wrapping
    /// searches again from just past the opposite window edge, on the same row
    /// or column.
    public static func neighbor(_ direction: KoreFocusDirection, in window: KoreWindowView, wrap: Bool = false) -> String? {
        guard let current = window.focusedBlockID else { return nil }
        var placed: [(id: String, rect: KoreRect, layer: Int)] = []
        for (index, layer) in window.layers.enumerated() where !layer.isMinimized {
            guard let root = layer.layout else { continue }
            func walk(_ n: KoreViewLayoutNode) {
                if let id = n.blockID { placed.append((id, n.rect, index)) }
                if let s = n.split { walk(s.before); walk(s.after) }
            }
            walk(root)
        }
        guard let from = placed.first(where: { $0.id == current })?.rect else { return nil }
        let others = placed.filter { $0.id != current }
        if let hit = best(direction, from: from, among: others) { return hit }
        guard wrap else { return nil }
        let start: KoreRect
        switch direction {
        case .right: start = KoreRect(x: -from.w, y: from.y, w: from.w, h: from.h)
        case .left: start = KoreRect(x: 1, y: from.y, w: from.w, h: from.h)
        case .down: start = KoreRect(x: from.x, y: -from.h, w: from.w, h: from.h)
        case .up: start = KoreRect(x: from.x, y: 1, w: from.w, h: from.h)
        }
        let hit = best(direction, from: start, among: placed)
        return hit == current ? nil : hit
    }

    private static func best(_ direction: KoreFocusDirection, from cur: KoreRect, among candidates: [(id: String, rect: KoreRect, layer: Int)]) -> String? {
        let eps = epsilon
        var winner: (noOverlap: Bool, gap: Double, offset: Double, layer: Int, id: String)?
        for c in candidates {
            let r = c.rect
            let inDirection: Bool, gap: Double, overlap: Double, offset: Double
            switch direction {
            case .right:
                inDirection = r.x >= cur.maxX - eps; gap = max(0, r.x - cur.maxX)
                overlap = min(cur.maxY, r.maxY) - max(cur.y, r.y); offset = abs(r.midY - cur.midY)
            case .left:
                inDirection = r.maxX <= cur.x + eps; gap = max(0, cur.x - r.maxX)
                overlap = min(cur.maxY, r.maxY) - max(cur.y, r.y); offset = abs(r.midY - cur.midY)
            case .down:
                inDirection = r.y >= cur.maxY - eps; gap = max(0, r.y - cur.maxY)
                overlap = min(cur.maxX, r.maxX) - max(cur.x, r.x); offset = abs(r.midX - cur.midX)
            case .up:
                inDirection = r.maxY <= cur.y + eps; gap = max(0, cur.y - r.maxY)
                overlap = min(cur.maxX, r.maxX) - max(cur.x, r.x); offset = abs(r.midX - cur.midX)
            }
            guard inDirection else { continue }
            let cand = (noOverlap: overlap <= eps, gap: gap, offset: offset, layer: c.layer, id: c.id)
            guard let w = winner else { winner = cand; continue }
            if cand.noOverlap != w.noOverlap {
                if !cand.noOverlap { winner = cand }
            } else if abs(cand.gap - w.gap) > eps {
                if cand.gap < w.gap { winner = cand }
            } else if abs(cand.offset - w.offset) > eps {
                if cand.offset < w.offset { winner = cand }
            } else if cand.layer > w.layer {
                winner = cand
            }
        }
        return winner?.id
    }
}
