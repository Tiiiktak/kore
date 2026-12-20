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

    func testShellLayoutSpecEncodesLaunchOptions() throws {
        let spec = KoreLayoutSpec.shell(
            label: "Claude Dev",
            cwd: "~/workspace/kore",
            command: ["claude", "--resume"],
            provider: "claude",
            host: "host:gpu-1"
        )
        let data = try JSONEncoder().encode(spec.json)
        let expected = Data(#"{"block":{"flavor":"kore.terminal.shell","label":"Claude Dev","host":"host:gpu-1","options":{"cwd":"~/workspace/kore","command":["claude","--resume"],"provider":"claude"}}}"#.utf8)
        try assertSameJSON(data, expected, "shellLayoutSpec options")

        let plainData = try JSONEncoder().encode(KoreLayoutSpec.shell.json)
        let plainExpected = Data(#"{"block":{"flavor":"kore.terminal.shell"}}"#.utf8)
        try assertSameJSON(plainData, plainExpected, "plain shell spec omits empty options")
    }
}

// MARK: - Default labels

final class DefaultLabelTests: XCTestCase {
    func testDefaultLabelMatchesRust() {
        XCTAssertEqual(KoreDefaultLabel.make("Window", "window:01234567-89ab-cdef-0123-456789abcdef"), "Window 89abcdef")
        XCTAssertEqual(KoreDefaultLabel.make("Block", "ab12"), "Block ab12")
    }
}
