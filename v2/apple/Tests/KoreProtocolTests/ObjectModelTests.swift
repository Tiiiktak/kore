import CoreGraphics
import Foundation
import XCTest
@testable import KoreProtocol

/// Parses JSON (fragments allowed) into Foundation objects for semantic comparison.
func jsonObject(_ data: Data) throws -> NSObject {
    try XCTUnwrap(JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]) as? NSObject)
}

func canonicalJSON(_ data: Data) -> String {
    guard let o = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]),
          let d = try? JSONSerialization.data(withJSONObject: o, options: [.sortedKeys, .fragmentsAllowed]) else { return String(decoding: data, as: UTF8.self) }
    return String(decoding: d, as: UTF8.self)
}

func assertSameJSON(_ a: Data, _ b: Data, _ message: String, file: StaticString = #filePath, line: UInt = #line) throws {
    let x = try jsonObject(a), y = try jsonObject(b)
    XCTAssertTrue(x.isEqual(y), "\(message)\n  swift: \(canonicalJSON(a))\n  rust:  \(canonicalJSON(b))", file: file, line: line)
}

private func reencode<T: Codable>(_ type: T.Type, _ data: Data) throws -> Data {
    try JSONEncoder().encode(JSONDecoder().decode(T.self, from: data))
}

/// Decodes `data` as the Swift mirror of the Rust type `name` and re-encodes it.
private func reencode(rustType name: String, _ data: Data) throws -> Data {
    switch name {
    case "SessionView", "SessionEntityView": return try reencode(KoreSessionView.self, data)
    case "WindowView": return try reencode(KoreWindowView.self, data)
    case "LayerView": return try reencode(KoreLayerView.self, data)
    case "ViewLayoutNode", "TreeToView": return try reencode(KoreViewLayoutNode.self, data)
    case "ViewSplit": return try reencode(KoreViewSplit.self, data)
    case "BlockView": return try reencode(KoreBlockView.self, data)
    case "SessionSummary": return try reencode(KoreSessionSummary.self, data)
    case "BlockListing": return try reencode(KoreBlockListing.self, data)
    case "SplitDirection": return try reencode(KoreSplitDirection.self, data)
    case "LayerKind": return try reencode(KoreLayerKind.self, data)
    case "LayerState": return try reencode(KoreLayerState.self, data)
    case "Placement": return try reencode(KorePlacement.self, data)
    case "FocusDirection": return try reencode(KoreFocusDirection.self, data)
    case "ClientKind": return try reencode(KoreClientKind.self, data)
    case "Platform": return try reencode(KorePlatform.self, data)
    case "ConnectionState": return try reencode(KoreConnectionState.self, data)
    case "Migrate", "MigratePending": return try reencode(KoreSessionView.self, data)
    default: throw NSError(domain: "unknown rust type \(name)", code: 0)
    }
}

final class ObjectModelTests: XCTestCase {
    /// Every input serde accepted decodes in Swift and re-encodes to serde's
    /// JSON; every input serde rejected fails to decode in Swift.
    func testDecodeAndEncodeMatchRustSerde() throws {
        var checked = 0
        for g in rustGoldens {
            // These inputs are Rust store or v2.0 formats; their outputs are
            // checked in testRustOutputsRoundTrip and the adapter tests.
            if ["SessionEntityView", "TreeToView", "Migrate", "MigratePending"].contains(g.type) { continue }
            // Known divergence: Foundation's JSONDecoder reads `1.0` as an
            // integer and Codable can't see the number's text; serde rejects it.
            if g.name == "session_revision_float" {
                XCTAssertEqual(try JSONDecoder().decode(KoreSessionView.self, from: Data(g.input.utf8)).revision, 1)
                continue
            }
            let input = Data(g.input.utf8)
            if let output = g.output {
                let swift = try reencode(rustType: g.type, input)
                try assertSameJSON(swift, Data(output.utf8), g.name)
            } else {
                XCTAssertThrowsError(try reencode(rustType: g.type, input), "\(g.name): serde rejects this input")
            }
            checked += 1
        }
        XCTAssertEqual(checked, 85)
    }

    /// JSON the Rust types wrote reads back and re-encodes unchanged.
    func testRustOutputsRoundTrip() throws {
        for g in rustGoldens {
            guard let output = g.output else { continue }
            let data = Data(output.utf8)
            try assertSameJSON(try reencode(rustType: g.type, data), data, "\(g.name) round trip")
        }
    }

    func testRexSessionViewExample() throws {
        let g = try XCTUnwrap(rustGoldens.first { $0.name == "rex_view_example" })
        let view = try JSONDecoder().decode(KoreSessionView.self, from: Data(g.input.utf8))
        XCTAssertEqual(view.revision, 7)
        XCTAssertEqual(view.label, "work")
        let window = try XCTUnwrap(view.activeWindow)
        XCTAssertEqual(window.label, "editor")
        XCTAssertEqual(window.layers.count, 1)
        let tiled = window.layers[0]
        XCTAssertEqual(tiled.kind, .tiled)
        XCTAssertEqual(tiled.bounds, .full)
        XCTAssertNil(tiled.state)
        let split = try XCTUnwrap(tiled.layout?.split)
        XCTAssertEqual(split.direction, .horizontal)
        XCTAssertEqual(split.ratio, 0.5)
        XCTAssertEqual(split.after.rect, KoreRect(x: 0.5, y: 0, w: 0.5, h: 1))
        XCTAssertEqual(window.blockIDs, ["block:01234567-89ab-cdef-0123-456789abcde1", "block:01234567-89ab-cdef-0123-456789abcde2"])
        XCTAssertEqual(tiled.blocks[1].label, "logs")
        XCTAssertEqual(tiled.blocks[1].owner, "client:<uuid>")
        XCTAssertTrue(tiled.blocks[1].isReachable)
        // Rust's golden test asserts that serde writes the Rex example back
        // unchanged; Swift matches serde's output.
        try assertSameJSON(try JSONEncoder().encode(view), Data(try XCTUnwrap(g.output).utf8), "rex example")
        try assertSameJSON(try JSONEncoder().encode(view), Data(g.input.utf8), "rex example re-encodes as given")
    }

    func testRustSplitRectsMatchSwiftSplitArithmetic() throws {
        // Every split rect Rust derived (`TreeNode::to_view`) equals Swift's
        // `KoreRect.split`, bit for bit.
        var splits = 0
        func check(_ n: KoreViewLayoutNode, _ name: String) {
            guard let s = n.split else { return }
            let (b, a) = n.rect.split(s.direction, ratio: s.ratio)
            XCTAssertEqual(b, s.before.rect, name); XCTAssertEqual(a, s.after.rect, name)
            splits += 1
            check(s.before, name); check(s.after, name)
        }
        for g in rustGoldens where ["SessionEntityView", "TreeToView", "Migrate", "MigratePending"].contains(g.type) {
            let data = Data(try XCTUnwrap(g.output).utf8)
            if g.type == "TreeToView" {
                check(try JSONDecoder().decode(KoreViewLayoutNode.self, from: data), g.name)
            } else {
                let view = try JSONDecoder().decode(KoreSessionView.self, from: data)
                for w in view.windows { for l in w.layers { if let n = l.layout { check(n, g.name) } } }
            }
        }
        XCTAssertGreaterThanOrEqual(splits, 8)
        let third = KoreRect(x: 0.1, y: 0.5, w: 0.4, h: 0.4).split(.horizontal, ratio: 0.5).after
        XCTAssertEqual(third.x, 0.30000000000000004)
    }

    func testLenientFieldsInsideViews() throws {
        let split = try JSONDecoder().decode(KoreViewSplit.self, from: Data(#"{"split_id":"split:x","direction":"sideways","ratio":0.5,"before":{"rect":[0,0,0.5,1],"block_id":"block:a"},"after":{"rect":[0.5,0,0.5,1],"block_id":"block:b"}}"#.utf8))
        XCTAssertEqual(split.direction, .horizontal)
        XCTAssertThrowsError(try JSONDecoder().decode(KoreSplitDirection.self, from: Data(#""sideways""#.utf8)), "strict on its own")
        let layer = try JSONDecoder().decode(KoreLayerView.self, from: Data(#"{"layer_id":"layer:x","kind":"sidebar","bounds":[0.1,0.1,0.5,0.5],"layout":null,"blocks":null,"state":"hidden","future":1}"#.utf8))
        XCTAssertEqual(layer.kind, .floating)
        XCTAssertNil(layer.state)
        XCTAssertFalse(layer.isMinimized)
        XCTAssertEqual(layer.blocks, [])
        let encoded = try jsonObject(JSONEncoder().encode(layer)) as? NSDictionary
        XCTAssertEqual(encoded?["layout"] as? NSNull, NSNull(), "an empty layer writes layout: null")
        XCTAssertNil(encoded?["state"], "a normal layer leaves state out")
        XCTAssertNil(encoded?["future"], "unknown fields are dropped, as in serde")
        // `normal` passed to the initializer is stored as nil, as Rust's view projection does.
        XCTAssertNil(KoreLayerView(layerID: "layer:x", kind: .floating, state: .normal).state)
    }

    func testListResponsesTreatNullAsEmpty() throws {
        XCTAssertEqual(try JSONDecoder().decode(KoreListBlocksResponse.self, from: Data(#"{"blocks":null}"#.utf8)).blocks, [])
        XCTAssertEqual(try JSONDecoder().decode(KoreSessionListResponse.self, from: Data(#"{}"#.utf8)).sessions, [])
        let list = try JSONDecoder().decode(KoreListBlocksResponse.self, from: Data(#"{"blocks":[{"block_id":"block:a","label":"x","placement":"orbiting"}]}"#.utf8))
        XCTAssertEqual(list.blocks.first?.placement, .detached)
    }

    func testRevisionMustBeANonNegativeInteger() {
        XCTAssertThrowsError(try JSONDecoder().decode(KoreSessionView.self, from: Data(#"{"revision":-1,"session_id":"session:x"}"#.utf8)))
        XCTAssertThrowsError(try JSONDecoder().decode(KoreSessionView.self, from: Data(#"{"revision":1.5,"session_id":"session:x"}"#.utf8)))
    }

    func testStaleRevision() {
        let view = KoreSessionView(revision: 7, sessionID: "session:x")
        XCTAssertTrue(view.isStale(comparedTo: 8))
        XCTAssertFalse(view.isStale(comparedTo: 7))
        XCTAssertFalse(view.isStale(comparedTo: 3), "events can arrive out of revision order")
    }
}

// MARK: - v2.0 adapter

final class ObjectModelAdapterTests: XCTestCase {
    private func v20Block(_ id: String, session: String, name: String, host: String = "host-a", customTitle: String? = nil) throws -> KoreBlock {
        var object: [String: Any] = ["id": id, "name": name, "session_id": session, "host_id": host, "cwd": "/", "title": "t", "status": "running",
                                     "size": ["cols": 80, "rows": 24, "pixel_w": 0, "pixel_h": 0], "seq": 0, "created_at": 1, "updated_at": 1]
        if let customTitle { object["custom_title"] = customTitle }
        return try JSONDecoder().decode(KoreBlock.self, from: JSONSerialization.data(withJSONObject: object))
    }

    /// Replaces IDs the migration mints (and the adapter derives) and fields
    /// the adapter deliberately sets differently, so structure can be compared.
    private func normalized(_ view: KoreSessionView) -> KoreSessionView {
        var v = view
        v.revision = 0; v.sessionID = "S"; v.label = ""
        v.activeWindowID = v.activeWindowID.map { _ in "W" }
        func node(_ n: KoreViewLayoutNode) -> KoreViewLayoutNode {
            guard var s = n.split else { return n }
            s.splitID = "split"; s.before = node(s.before); s.after = node(s.after)
            return KoreViewLayoutNode(rect: n.rect, split: s)
        }
        v.windows = v.windows.map { w in
            var w = w
            w.windowID = "W"; w.label = ""
            w.layers = w.layers.map { l in
                var l = l; l.layerID = "L"; l.layout = l.layout.map(node)
                // Reachability is runtime state the Rust view callback supplies; the probe left it out.
                l.blocks = l.blocks.map { var b = $0; b.reachable = nil; return b }
                return l
            }
            return w
        }
        return v
    }

    func testAdapterMatchesRustMigration() throws {
        var cases = 0
        for g in rustGoldens where g.type == "Migrate" || g.type == "MigratePending" {
            let input = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(g.input.utf8)) as? [String: Any])
            let tree = try JSONDecoder().decode(KoreLayoutTree.self, from: JSONSerialization.data(withJSONObject: try XCTUnwrap(input["tree"])))
            let blocks = try (try XCTUnwrap(input["blocks"] as? [[String: String]])).enumerated().map { i, b in
                // Spread the blocks over v2.0 sessions: the adapter must ignore them.
                try v20Block(b["id"]!, session: "session-\(i)", name: b["label"]!, host: b["host"]!)
            }
            let pending = g.type == "MigratePending"
            let adapted = KoreObjectModelAdapter.adapt(blocks: blocks, tree: tree, sessionID: "host-1", label: "devbox", keepUnknownLeaves: pending)
            let rust = try JSONDecoder().decode(KoreSessionView.self, from: Data(try XCTUnwrap(g.output).utf8))
            XCTAssertEqual(normalized(adapted.view), normalized(rust), g.name)
            XCTAssertEqual(adapted.detachedBlockIDs, g.detached, g.name)
            if pending {
                let kept = try XCTUnwrap(adapted.view.activeWindow?.layers[0].blocks.first { $0.blockID == "ffffffff" })
                XCTAssertEqual(kept.label, "Block ffffffff")
                XCTAssertFalse(kept.isReachable)
                XCTAssertEqual(adapted.blocks.first { $0.blockID == "ffffffff" }?.reachable, false)
            }
            cases += 1
        }
        XCTAssertEqual(cases, 6)
    }

    /// The test daemon's shape: one host tree holding blocks of three v2.0
    /// sessions under one root. It must stay one window with every split.
    func testOneHostTreeWithBlocksFromThreeSessionsIsOneWindow() throws {
        let json = #"{"revision":4,"root":{"type":"split","id":"sp-1","dir":"row","ratio":0.5,"a":{"type":"leaf","block_id":"31f11593"},"b":{"type":"split","id":"sp-2","dir":"col","ratio":0.25,"a":{"type":"leaf","block_id":"4b1b8db3"},"b":{"type":"leaf","block_id":"1cdeac09"}}},"focused_block":"4b1b8db3","zoomed_block":null}"#
        let tree = try JSONDecoder().decode(KoreLayoutTree.self, from: Data(json.utf8))
        let blocks = [try v20Block("31f11593", session: "session-31f11593", name: "kore-31f11593"),
                      try v20Block("4b1b8db3", session: "session-4b1b8db3", name: "kore-4b1b8db3", customTitle: "logs"),
                      try v20Block("1cdeac09", session: "session-1cdeac09", name: "kore-1cdeac09"),
                      try v20Block("9a9a9a9a", session: "session-9a9a9a9a", name: "kore-9a9a9a9a")]
        let hostJSON = #"{"host_id":"devbox","label":"","hostname":"devbox.local","version":"2.0.0","online":true,"blocks":4,"uptime_s":1}"#
        let host = try JSONDecoder().decode(KoreHost.self, from: Data(hostJSON.utf8))
        let model = KoreObjectModelAdapter.adapt(blocks: blocks, tree: tree, host: host)

        let view = model.view
        XCTAssertEqual(view.sessionID, "devbox")
        XCTAssertEqual(view.label, "devbox.local", "an empty host label falls back to the hostname")
        XCTAssertEqual(view.revision, 4)
        XCTAssertEqual(view.windows.count, 1)
        let w = try XCTUnwrap(view.activeWindow)
        XCTAssertEqual(w.windowID, "window:devbox")
        XCTAssertEqual(w.layers.count, 1)
        XCTAssertEqual(w.layers[0].kind, .tiled)
        XCTAssertEqual(w.blockIDs, ["31f11593", "4b1b8db3", "1cdeac09"], "every block of the tree, whatever its v2.0 session")
        XCTAssertEqual(w.focusedBlockID, "4b1b8db3")
        XCTAssertNil(w.zoomedBlockID)
        let root = try XCTUnwrap(w.layers[0].layout?.split)
        XCTAssertEqual(root.splitID, "sp-1")
        XCTAssertEqual(root.direction, .horizontal)
        XCTAssertEqual(root.before.rect, KoreRect(x: 0, y: 0, w: 0.5, h: 1))
        let inner = try XCTUnwrap(root.after.split)
        XCTAssertEqual(inner.splitID, "sp-2")
        XCTAssertEqual(inner.direction, .vertical)
        XCTAssertEqual(inner.before.rect, KoreRect(x: 0.5, y: 0, w: 0.5, h: 0.25))
        XCTAssertEqual(inner.after.rect, KoreRect(x: 0.5, y: 0.25, w: 0.5, h: 0.75))
        XCTAssertEqual(w.layers[0].blocks.map(\.label), ["kore-31f11593", "logs", "kore-1cdeac09"])
        XCTAssertEqual(w.layers[0].blocks[0].creatorName, "kore.terminal")
        XCTAssertEqual(w.layers[0].blocks[0].flavor, "kore.terminal.shell")
        XCTAssertEqual(w.layers[0].blocks[0].hostID, "host-a")

        // The block the tree doesn't place is detached: listed, not drawn.
        XCTAssertEqual(model.detachedBlockIDs, ["9a9a9a9a"])
        XCTAssertEqual(model.blocks.map(\.blockID), ["1cdeac09", "31f11593", "4b1b8db3", "9a9a9a9a"], "sorted by block_id")
        XCTAssertEqual(model.blocks.map(\.placement), [.placed, .placed, .placed, .detached])
        XCTAssertEqual(model.blocks.map(\.windowID), ["window:devbox", "window:devbox", "window:devbox", nil])

        // It draws with all three panes and both dividers.
        let layout = KoreWindowLayout(window: w, size: CGSize(width: 800, height: 400))
        XCTAssertEqual(layout.blocks.map(\.blockID), ["31f11593", "4b1b8db3", "1cdeac09"])
        XCTAssertEqual(layout.dividers.map(\.splitID), ["sp-1", "sp-2"])
        XCTAssertEqual(KoreFocusNavigation.neighbor(.left, in: w), "31f11593")

        // The adapted view encodes as a v2.1 view and reads back the same.
        XCTAssertEqual(try JSONDecoder().decode(KoreSessionView.self, from: JSONEncoder().encode(view)), view)
    }

    func testUnknownLeavesAndNodesAreDroppedByDefault() throws {
        let json = #"{"revision":2,"root":{"type":"split","id":"sp-1","dir":"row","ratio":0.5,"a":{"type":"split","id":"sp-2","dir":"col","ratio":0.25,"a":{"type":"leaf","block_id":"a1"},"b":{"type":"leaf","block_id":"gone"}},"b":{"type":"future"}},"focused_block":"gone","zoomed_block":"gone"}"#
        let tree = try JSONDecoder().decode(KoreLayoutTree.self, from: Data(json.utf8))
        let model = KoreObjectModelAdapter.adapt(blocks: [try v20Block("a1", session: "s", name: "n")], tree: tree, sessionID: "h", label: "h")
        let w = try XCTUnwrap(model.view.activeWindow)
        XCTAssertEqual(w.layers[0].layout, KoreViewLayoutNode(rect: .full, blockID: "a1"), "both splits collapse")
        XCTAssertEqual(w.focusedBlockID, "a1")
        XCTAssertNil(w.tiledZoomedBlockID)
        XCTAssertEqual(model.detachedBlockIDs, [])
    }

    func testAdapterWithoutTree() throws {
        let model = KoreObjectModelAdapter.adapt(blocks: [try v20Block("a1", session: "s", name: "n")], tree: nil, sessionID: "h", label: "box")
        XCTAssertEqual(model.view, KoreSessionView(revision: 0, sessionID: "h", label: "box"))
        XCTAssertEqual(model.blocks.map(\.placement), [.detached])
        XCTAssertEqual(model.detachedBlockIDs, ["a1"])
    }

    func testDefaultLabelMatchesRust() {
        // Rust test: default_label("Window", "window:01234567-89ab-cdef-0123-456789abcdef") == "Window 89abcdef".
        XCTAssertEqual(KoreObjectModelAdapter.defaultLabel("Window", "window:01234567-89ab-cdef-0123-456789abcdef"), "Window 89abcdef")
        XCTAssertEqual(KoreObjectModelAdapter.defaultLabel("Block", "ab12"), "Block ab12")
    }
}
