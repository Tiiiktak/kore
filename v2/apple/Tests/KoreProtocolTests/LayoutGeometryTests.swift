import CoreGraphics
import Foundation
import XCTest
@testable import KoreProtocol

private func leaf(_ id: String, _ r: KoreRect) -> KoreViewLayoutNode { KoreViewLayoutNode(rect: r, blockID: id) }

/// Builds a node the way the daemon does: child rects from `KoreRect.split`.
private func split(_ id: String, _ d: KoreSplitDirection, _ ratio: Double, _ rect: KoreRect,
                   _ before: (KoreRect) -> KoreViewLayoutNode, _ after: (KoreRect) -> KoreViewLayoutNode) -> KoreViewLayoutNode {
    let (b, a) = rect.split(d, ratio: ratio)
    return KoreViewLayoutNode(rect: rect, split: KoreViewSplit(splitID: id, direction: d, ratio: ratio, before: before(b), after: after(a)))
}

private func layer(_ id: String, _ kind: KoreLayerKind, _ bounds: KoreRect, _ layout: KoreViewLayoutNode?, state: KoreLayerState? = nil) -> KoreLayerView {
    KoreLayerView(layerID: id, kind: kind, bounds: bounds, layout: layout,
                  blocks: (layout?.blockIDs ?? []).map { KoreBlockView(blockID: $0) }, state: state)
}

/// a | (b over c), plus a floating layer holding d, and a minimized one holding e and f.
///
///     +-----+----+
///     |     | b  |
///     |  a  +----+     d floats at [0.25, 0.25, 0.5, 0.5]
///     |     | c  |
///     +-----+----+
private func sampleWindow(focus: String? = "a", tiledZoom: String? = nil, zoom: String? = nil) -> KoreWindowView {
    let tiled = split("split:1", .horizontal, 0.6, .full, { leaf("a", $0) }, {
        split("split:2", .vertical, 0.3, $0, { leaf("b", $0) }, { leaf("c", $0) })
    })
    let fBounds = KoreRect(x: 0.25, y: 0.25, w: 0.5, h: 0.5)
    let mBounds = KoreRect(x: 0.1, y: 0.5, w: 0.4, h: 0.4)
    return KoreWindowView(windowID: "window:1", label: "w", focusedBlockID: focus, layers: [
        layer("layer:t", .tiled, .full, tiled),
        layer("layer:f", .floating, fBounds, leaf("d", fBounds)),
        layer("layer:m", .floating, mBounds, split("split:3", .horizontal, 0.5, mBounds, { leaf("e", $0) }, { leaf("f", $0) }), state: .minimized),
    ], tiledZoomedBlockID: tiledZoom, zoomedBlockID: zoom)
}

final class LayoutGeometryTests: XCTestCase {
    let size = CGSize(width: 1000, height: 600)

    func testTiledAndFloatingFrames() {
        let layout = KoreWindowLayout(window: sampleWindow(), size: size, dividerThickness: 6)
        XCTAssertEqual(layout.blocks.map(\.blockID), ["a", "b", "c", "d"], "back to front; the minimized layer is not drawn")
        XCTAssertEqual(layout.frame(of: "a"), CGRect(x: 0, y: 0, width: 600, height: 600))
        XCTAssertEqual(layout.frame(of: "b"), CGRect(x: 600, y: 0, width: 400, height: 180))
        XCTAssertEqual(layout.frame(of: "c"), CGRect(x: 600, y: 180, width: 400, height: 420))
        XCTAssertEqual(layout.frame(of: "d"), CGRect(x: 250, y: 150, width: 500, height: 300))
        XCTAssertNil(layout.frame(of: "e"))
        XCTAssertEqual(layout.layers.map(\.layerID), ["layer:t", "layer:f"])
        XCTAssertEqual(layout.layers[1].frame, CGRect(x: 250, y: 150, width: 500, height: 300))
        XCTAssertNil(layout.zoomedBlockID)
        XCTAssertFalse(layout.blocks.contains { $0.isZoomed })
    }

    func testDividers() throws {
        let layout = KoreWindowLayout(window: sampleWindow(), size: size, dividerThickness: 6)
        XCTAssertEqual(layout.dividers.map(\.splitID), ["split:1", "split:2"], "the minimized layer's split is not offered")
        let d1 = layout.dividers[0], d2 = layout.dividers[1]
        XCTAssertEqual(d1.direction, .horizontal)
        XCTAssertEqual(d1.frame, CGRect(x: 597, y: 0, width: 6, height: 600))
        XCTAssertEqual(d1.splitFrame, CGRect(x: 0, y: 0, width: 1000, height: 600))
        XCTAssertEqual(d2.direction, .vertical)
        XCTAssertEqual(d2.frame, CGRect(x: 600, y: 177, width: 400, height: 6))
        XCTAssertEqual(d2.layerID, "layer:t")
        // Drag maths.
        XCTAssertEqual(d1.ratio(at: CGPoint(x: 250, y: 10)), 0.25, accuracy: 1e-12)
        XCTAssertEqual(d1.ratio(at: CGPoint(x: -50, y: 10)), 0.05, accuracy: 1e-12)
        XCTAssertEqual(d1.ratio(at: CGPoint(x: 2000, y: 10), minimum: 0.1), 0.9, accuracy: 1e-12)
        XCTAssertEqual(d2.ratio(at: CGPoint(x: 700, y: 300)), 0.5, accuracy: 1e-12)
        // Hit testing: a divider covered by the floating layer can't be grabbed.
        XCTAssertEqual(layout.divider(at: CGPoint(x: 600, y: 590))?.splitID, "split:1")
        XCTAssertNil(layout.divider(at: CGPoint(x: 600, y: 300)), "d covers split:1 there")
        XCTAssertEqual(layout.block(at: CGPoint(x: 600, y: 300))?.blockID, "d")
        XCTAssertEqual(layout.block(at: CGPoint(x: 100, y: 100))?.blockID, "a")
        XCTAssertNil(layout.block(at: CGPoint(x: 1001, y: 100)))
    }

    func testPixelSnappingLeavesNoGaps() {
        // Thirds of 1000 px: edges round, neighbours share them.
        let tiled = split("s1", .horizontal, 1.0 / 3.0, .full, { leaf("a", $0) }, {
            split("s2", .horizontal, 0.5, $0, { leaf("b", $0) }, { leaf("c", $0) })
        })
        let w = KoreWindowView(windowID: "w", layers: [layer("t", .tiled, .full, tiled)])
        let layout = KoreWindowLayout(window: w, size: CGSize(width: 1000, height: 10), scale: 2)
        let frames = layout.blocks.map(\.frame)
        XCTAssertEqual(frames[0].maxX, frames[1].minX)
        XCTAssertEqual(frames[1].maxX, frames[2].minX)
        XCTAssertEqual(frames[2].maxX, 1000)
        XCTAssertEqual(frames[0].width, 333.5)
        for f in frames { XCTAssertEqual((f.minX * 2).rounded(), f.minX * 2, "snapped to half points") }
        let raw = KoreWindowLayout(window: w, size: CGSize(width: 1000, height: 10), scale: 0)
        XCTAssertEqual(raw.blocks[0].frame.width, 1000.0 / 3.0, accuracy: 1e-9)
    }

    func testTiledZoomCoversWindowBehindFloatingLayers() {
        let layout = KoreWindowLayout(window: sampleWindow(focus: "c", tiledZoom: "c", zoom: "c"), size: size)
        XCTAssertEqual(layout.blocks.map(\.blockID), ["c", "d"])
        XCTAssertEqual(layout.blocks[0].frame, CGRect(origin: .zero, size: size))
        XCTAssertTrue(layout.blocks[0].isZoomed)
        XCTAssertEqual(layout.blocks[0].rect, KoreRect(x: 0.6, y: 0.3, w: 0.4, h: 0.7), "layouts keep their normal sizes")
        XCTAssertEqual(layout.frame(of: "d"), CGRect(x: 250, y: 150, width: 500, height: 300))
        XCTAssertEqual(layout.zoomedBlockID, "c")
        XCTAssertEqual(layout.dividers, [], "the tiled layer shows only the zoomed block")

        // Focus moved to a floating layer: the tiled zoom stays, behind it.
        let behind = KoreWindowLayout(window: sampleWindow(focus: "d", tiledZoom: "c"), size: size)
        XCTAssertEqual(behind.blocks.map(\.blockID), ["c", "d"])
        XCTAssertEqual(behind.block(at: CGPoint(x: 500, y: 300))?.blockID, "d")
        XCTAssertEqual(behind.block(at: CGPoint(x: 10, y: 10))?.blockID, "c")
    }

    func testFloatingZoomCoversEveryLayer() {
        let layout = KoreWindowLayout(window: sampleWindow(focus: "d", zoom: "d"), size: size)
        XCTAssertEqual(layout.blocks.map(\.blockID), ["a", "b", "c", "d"])
        XCTAssertEqual(layout.blocks.last?.frame, CGRect(origin: .zero, size: size))
        XCTAssertEqual(layout.blocks.last?.isZoomed, true)
        XCTAssertEqual(layout.zoomedBlockID, "d")
        XCTAssertEqual(layout.dividers, [])
        XCTAssertEqual(layout.block(at: CGPoint(x: 5, y: 5))?.blockID, "d")

        // A floating zoom in front of a tiled zoom.
        let both = KoreWindowLayout(window: sampleWindow(focus: "d", tiledZoom: "a", zoom: "d"), size: size)
        XCTAssertEqual(both.blocks.map(\.blockID), ["a", "d"])
        XCTAssertTrue(both.blocks.allSatisfy(\.isZoomed))
        XCTAssertEqual(both.zoomedBlockID, "d")
    }

    func testZoomOnAMinimizedOrMissingBlockIsIgnored() {
        let layout = KoreWindowLayout(window: sampleWindow(tiledZoom: "nope", zoom: "e"), size: size)
        XCTAssertEqual(layout.blocks.map(\.blockID), ["a", "b", "c", "d"])
        XCTAssertNil(layout.zoomedBlockID)
        XCTAssertEqual(layout.dividers.count, 2)
    }

    func testEmptyWindow() {
        let w = KoreWindowView(windowID: "w", layers: [layer("t", .tiled, .full, nil)])
        let layout = KoreWindowLayout(window: w, size: size)
        XCTAssertEqual(layout.blocks, []); XCTAssertEqual(layout.layers, []); XCTAssertEqual(layout.dividers, [])
    }

    func testRustViewLaysOut() throws {
        // The view Rust projected from a store (`SessionEntity::view`).
        let g = try XCTUnwrap(rustGoldens.first { $0.name == "rust_entity_view" })
        let view = try JSONDecoder().decode(KoreSessionView.self, from: Data(try XCTUnwrap(g.output).utf8))
        let window = try XCTUnwrap(view.activeWindow)
        let layout = KoreWindowLayout(window: window, size: CGSize(width: 1000, height: 1000))
        XCTAssertEqual(layout.blocks.map { String($0.blockID.suffix(1)) }, ["1", "2", "3", "4"])
        XCTAssertEqual(layout.zoomedBlockID, window.focusedBlockID)
        XCTAssertEqual(layout.blocks.last?.frame, CGRect(x: 0, y: 0, width: 1000, height: 1000))
    }
}

final class FocusNavigationTests: XCTestCase {
    func testPaneOrder() {
        XCTAssertEqual(KoreFocusNavigation.paneOrder(sampleWindow()), ["a", "b", "c", "d"], "tiled layout, then floating back to front; minimized left out")
    }

    func testNextAndPreviousPane() {
        typealias N = KoreFocusNavigation
        XCTAssertEqual(N.nextPane(in: sampleWindow(focus: "a")), "b")
        XCTAssertEqual(N.nextPane(in: sampleWindow(focus: "c")), "d", "floating layers follow the layout")
        XCTAssertNil(N.nextPane(in: sampleWindow(focus: "d")), "no wrap by default")
        XCTAssertEqual(N.nextPane(in: sampleWindow(focus: "d"), wrap: true), "a")
        XCTAssertEqual(N.previousPane(in: sampleWindow(focus: "b")), "a")
        XCTAssertNil(N.previousPane(in: sampleWindow(focus: "a")))
        XCTAssertEqual(N.previousPane(in: sampleWindow(focus: "a"), wrap: true), "d")
        XCTAssertEqual(N.nextPane(in: sampleWindow(focus: nil)), "a")
        XCTAssertEqual(N.previousPane(in: sampleWindow(focus: nil)), "d")

        let single = KoreWindowView(windowID: "w", focusedBlockID: "a", layers: [layer("t", .tiled, .full, leaf("a", .full))])
        XCTAssertNil(N.nextPane(in: single, wrap: true), "wrapping onto itself changes nothing")
        XCTAssertNil(N.nextPane(in: KoreWindowView(windowID: "w")))
    }

    func testDirectionalNeighbourInTiledGrid() {
        typealias N = KoreFocusNavigation
        // Without the floating layers, to test the tiled rules on their own.
        var w = sampleWindow()
        w.layers = [w.layers[0]]
        func go(_ from: String, _ d: KoreFocusDirection, wrap: Bool = false) -> String? {
            var x = w; x.focusedBlockID = from
            return N.neighbor(d, in: x, wrap: wrap)
        }
        // b and c both touch a with no gap; by centre, a is at y 0.5, b at
        // 0.15 and c at 0.65, so c is nearer.
        XCTAssertEqual(go("a", .right), "c")
        XCTAssertEqual(go("b", .left), "a")
        XCTAssertEqual(go("c", .up), "b")
        XCTAssertEqual(go("b", .down), "c")
        XCTAssertNil(go("b", .right))
        XCTAssertNil(go("a", .up))
        XCTAssertEqual(go("b", .right, wrap: true), "a", "wraps to the far side of the same row")
        XCTAssertEqual(go("c", .down, wrap: true), "b", "wraps to the top of the same column")
        XCTAssertEqual(go("a", .left, wrap: true), "c", "wraps to the right edge; c's centre is nearer a's than b's")
        let stack = KoreWindowView(windowID: "w", focusedBlockID: "top", layers: [layer("t", .tiled, .full,
            split("s", .vertical, 0.5, .full, { leaf("top", $0) }, { leaf("bottom", $0) }))])
        XCTAssertNil(N.neighbor(.left, in: stack, wrap: true), "top is alone in its row; wrapping lands on itself")
        XCTAssertEqual(N.neighbor(.up, in: stack, wrap: true), "bottom")
        XCTAssertNil(N.neighbor(.right, in: KoreWindowView(windowID: "w", layers: w.layers)), "no focused block")
    }

    func testV20EqualTieGoesToLayoutOrder() {
        // The v2.0 daemon's test: a | (b over c) at 0.5/0.5; from a, right is b.
        let tiled = split("s1", .horizontal, 0.5, .full, { leaf("a", $0) }, { split("s2", .vertical, 0.5, $0, { leaf("b", $0) }, { leaf("c", $0) }) })
        let w = KoreWindowView(windowID: "w", focusedBlockID: "a", layers: [layer("t", .tiled, .full, tiled)])
        XCTAssertEqual(KoreFocusNavigation.neighbor(.right, in: w), "b")
    }

    func testOverlapBeatsNearerNonOverlapping() {
        // x sits left; y is right and overlaps x's rows but far away; z is
        // right, nearer, but below x's rows.
        let w = KoreWindowView(windowID: "w", focusedBlockID: "x", layers: [
            layer("t", .tiled, .full, nil),
            layer("f1", .floating, KoreRect(x: 0, y: 0, w: 0.2, h: 0.2), leaf("x", KoreRect(x: 0, y: 0, w: 0.2, h: 0.2))),
            layer("f2", .floating, KoreRect(x: 0.8, y: 0.1, w: 0.2, h: 0.2), leaf("y", KoreRect(x: 0.8, y: 0.1, w: 0.2, h: 0.2))),
            layer("f3", .floating, KoreRect(x: 0.3, y: 0.5, w: 0.2, h: 0.2), leaf("z", KoreRect(x: 0.3, y: 0.5, w: 0.2, h: 0.2))),
        ])
        XCTAssertEqual(KoreFocusNavigation.neighbor(.right, in: w), "y")
    }

    func testEquallyCloseFrontLayerWins() {
        // A floating block exactly over tiled block t2: same rect, same
        // distance from t1, so the one in front (the floating block) wins
        // (rex-api/session.focus_direction.txt).
        let tiled = split("s", .horizontal, 0.5, .full, { leaf("t1", $0) }, { leaf("t2", $0) })
        let over = KoreRect(x: 0.5, y: 0, w: 0.5, h: 1)
        let w = KoreWindowView(windowID: "w", focusedBlockID: "t1", layers: [
            layer("t", .tiled, .full, tiled),
            layer("f", .floating, over, leaf("fl", over)),
        ])
        XCTAssertEqual(KoreFocusNavigation.neighbor(.right, in: w), "fl")
        var minimized = w
        minimized.layers[1].state = .minimized
        XCTAssertEqual(KoreFocusNavigation.neighbor(.right, in: minimized), "t2", "a minimized layer is not on screen")
    }

    func testFloatingBlockNeighbours() {
        // d floats over the middle of the window. a ends at 0.6, past d's left
        // edge at 0.25, so a doesn't lie to d's left; b and c start at 0.6,
        // before d's right edge at 0.75, so they don't lie to its right.
        let w = sampleWindow(focus: "d")
        XCTAssertNil(KoreFocusNavigation.neighbor(.left, in: w), "a overlaps d, so it doesn't lie to its left")
        XCTAssertEqual(KoreFocusNavigation.neighbor(.right, in: w), nil, "b and c start at 0.6, inside d")
        var small = w
        let r = KoreRect(x: 0.1, y: 0.1, w: 0.2, h: 0.2)
        small.layers[1] = layer("layer:f", .floating, r, leaf("d", r))
        XCTAssertEqual(KoreFocusNavigation.neighbor(.right, in: small), "b", "b overlaps d's rows and starts past its right edge")
    }
}
