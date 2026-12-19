import Foundation
import XCTest
@testable import KoreProtocol

/// Monotonic scrollback coordinates (PROTOCOL_V2 §2.6): the fields decode
/// when a daemon sends them and default when it does not.
final class ScrollbackCoordinateTests: XCTestCase {
    private func snapshot(_ extra: [String: Any]) throws -> ViewportSnapshot {
        var json: [String: Any] = [
            "size": ["cols": 80, "rows": 24], "cursor": ["x": 0, "y": 0, "visible": true, "style": 0],
            "mode_bits": 0, "seq": 7, "scrollback_lines": 1200, "viewport_ansi": "",
        ]
        json.merge(extra) { $1 }
        return try JSONDecoder().decode(ViewportSnapshot.self, from: JSONSerialization.data(withJSONObject: json))
    }

    private func chunk(_ json: String) throws -> KoreScrollbackChunk {
        try JSONDecoder().decode(KoreScrollbackChunk.self, from: Data(json.utf8))
    }

    func testSnapshotCoordinatesDecode() throws {
        let current = try snapshot(["scrollback_base_line": 3500, "scrollback_epoch": 2])
        XCTAssertEqual(current.scrollbackBaseLine, 3500)
        XCTAssertEqual(current.scrollbackEpoch, 2)

        let legacy = try snapshot([:])
        XCTAssertNil(legacy.scrollbackBaseLine)
        XCTAssertNil(legacy.scrollbackEpoch, "older daemons send neither field")
        XCTAssertNil(try snapshot(["scrollback_epoch": 0]).scrollbackEpoch, "0 is the daemon's serde default, not an epoch")
    }

    func testChunkCoordinatesDecode() throws {
        let current = try chunk(#"{"start_line":3600,"total_lines":1200,"base_line":3500,"epoch":2,"lines":["a","b"]}"#)
        XCTAssertEqual(current.startLine, 3600)
        XCTAssertEqual(current.baseLine, 3500)
        XCTAssertEqual(current.epoch, 2)
        XCTAssertEqual(current.endLine, 4700)

        let legacy = try chunk(#"{"start_line":10,"total_lines":50,"lines":["x"]}"#)
        XCTAssertEqual(legacy.baseLine, 0)
        XCTAssertNil(legacy.epoch)
        XCTAssertEqual(legacy.endLine, 50)
    }

    func testRequestCarriesTheEpochOnlyWhenKnown() throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let withEpoch = String(decoding: try encoder.encode(ScrollbackRequest(beforeLine: 3600, count: 200, epoch: 2)), as: UTF8.self)
        XCTAssertEqual(withEpoch, #"{"before_line":3600,"count":200,"epoch":2}"#)
        let legacy = String(decoding: try encoder.encode(ScrollbackRequest(beforeLine: nil, count: 200, epoch: nil)), as: UTF8.self)
        XCTAssertEqual(legacy, #"{"count":200}"#, "older daemons see the request they know")
    }

    func testPagesSurviveSnapshotsOfTheSameEpoch() throws {
        var state = KoreScrollbackState()
        state.observeSnapshot(epoch: 1, baseLine: 0, totalLines: 1000)
        XCTAssertEqual(state.beginLoadPage(), 1000, "the first page ends at the newest line")
        state.merge(KoreScrollbackChunk(startLine: 800, totalLines: 1000, lines: (800..<1000).map { "L\($0)" },
                                        baseLine: 0, epoch: 1))
        XCTAssertEqual(state.linesByIndex[800], "L800")

        // The daemon trimmed 300 lines and wrote 500 more; numbers did not move.
        XCTAssertTrue(state.observeSnapshot(epoch: 1, baseLine: 300, totalLines: 1200))
        XCTAssertEqual(state.linesByIndex[800], "L800", "same epoch: loaded lines keep their numbers")
        XCTAssertEqual(state.baseLine, 300)
        XCTAssertEqual(state.beginLoadPage(), 800)
        state.merge(KoreScrollbackChunk(startLine: 300, totalLines: 1200, lines: (300..<800).map { "L\($0)" },
                                        baseLine: 300, epoch: 1))
        XCTAssertFalse(state.hasMore, "the oldest line the daemon keeps is loaded")
        XCTAssertNil(state.beginLoadPage())

        XCTAssertFalse(state.observeSnapshot(epoch: 2, baseLine: 0, totalLines: 40), "a new epoch drops everything")
        XCTAssertTrue(state.isEmpty)
        XCTAssertEqual(state.epoch, 2)
        XCTAssertFalse(state.observeSnapshot(epoch: nil, baseLine: 0, totalLines: 40), "without epochs nothing is kept")
    }

    func testEpochMismatchReplyDropsPages() {
        var state = KoreScrollbackState()
        state.observeSnapshot(epoch: 1, baseLine: 0, totalLines: 500)
        _ = state.beginLoadPage()
        state.merge(KoreScrollbackChunk(startLine: 300, totalLines: 500, lines: (300..<500).map { "L\($0)" },
                                        baseLine: 0, epoch: 1))
        XCTAssertNotNil(state.beginLoadPage())
        // The width changed on the daemon: it answers with no lines and its new epoch.
        state.merge(KoreScrollbackChunk(startLine: 0, totalLines: 480, lines: [], baseLine: 0, epoch: 2))
        XCTAssertTrue(state.isEmpty)
        XCTAssertEqual(state.epoch, 2)
        XCTAssertEqual(state.totalLines, 480)
        XCTAssertFalse(state.isLoadingPage)
    }

    func testLegacyPagesStillMerge() {
        var state = KoreScrollbackState()
        XCTAssertEqual(state.beginLoadPage(), 0)
        state.cancelLoadPage()
        state.merge(KoreScrollbackChunk(startLine: 30, totalLines: 50, lines: (30..<50).map { "L\($0)" }))
        XCTAssertEqual(state.oldestLoadedLine, 30)
        XCTAssertTrue(state.hasMore)
        XCTAssertNil(state.epoch)
    }

    func testLatePagesOfAnOlderEpochAreDropped() {
        var state = KoreScrollbackState()
        state.observeSnapshot(epoch: 1, baseLine: 0, totalLines: 500)
        state.observeSnapshot(epoch: 2, baseLine: 0, totalLines: 300)
        // A page requested in epoch 1 arrives after the epoch-2 snapshot.
        let inserted = state.merge(KoreScrollbackChunk(startLine: 300, totalLines: 500, lines: ["old"], baseLine: 0, epoch: 1))
        XCTAssertFalse(inserted)
        XCTAssertEqual(state.epoch, 2, "epochs never go back")
        XCTAssertTrue(state.isEmpty)
        XCTAssertEqual(state.totalLines, 300)
        state.merge(KoreScrollbackChunk(startLine: 299, totalLines: 300, lines: ["new"], baseLine: 0, epoch: 2))
        XCTAssertEqual(state.linesByIndex[299], "new")
    }

    func testAfterAReflowOnlyANewerEpochIsTaken() {
        var state = KoreScrollbackState()
        state.observeSnapshot(epoch: 3, baseLine: 0, totalLines: 100)
        state.merge(KoreScrollbackChunk(startLine: 90, totalLines: 100, lines: Array(repeating: "x", count: 10), baseLine: 0, epoch: 3))
        state.expectNewerEpoch()
        XCTAssertTrue(state.isEmpty)
        XCTAssertFalse(state.merge(KoreScrollbackChunk(startLine: 80, totalLines: 100, lines: ["late"], baseLine: 0, epoch: 3)),
                       "a page of the reflowed epoch is stale")
        XCTAssertTrue(state.isEmpty)
        state.merge(KoreScrollbackChunk(startLine: 60, totalLines: 70, lines: Array(repeating: "y", count: 10), baseLine: 0, epoch: 4))
        XCTAssertEqual(state.epoch, 4)
        XCTAssertEqual(state.oldestLoadedLine, 60)
    }
}
