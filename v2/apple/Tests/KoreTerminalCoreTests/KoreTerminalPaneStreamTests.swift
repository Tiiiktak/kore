import XCTest
import KoreProtocol
@testable import KoreTerminalCore

final class KoreTerminalPaneStreamTests: XCTestCase {
    private func snapshotFrame(seq: UInt64, ansi: String) throws -> BinaryFrame {
        let body = try JSONSerialization.data(withJSONObject: [
            "size": ["cols": 20, "rows": 4], "cursor": ["x": ansi.count, "y": 0, "visible": true, "style": 0],
            "mode_bits": KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap, "seq": seq,
            "scrollback_lines": 0, "viewport_ansi": ansi,
        ])
        var payload = Data("KORESNP1".utf8)
        payload.append(0)
        var crc = Self.crc32(body).bigEndian
        payload.append(Data(bytes: &crc, count: 4))
        payload.append(body)
        return BinaryFrame(type: .termViewport, subID: 1, seq: seq, payload: payload)
    }

    private func data(_ text: String, seq: UInt64) -> BinaryFrame {
        BinaryFrame(type: .termData, subID: 1, seq: seq, payload: Data(text.utf8))
    }

    private func ack(seq: UInt64, delta: Int) -> BinaryFrame {
        BinaryFrame(type: .termResumeAck, subID: 1, seq: seq,
                    payload: Data(#"{"resumed":true,"cols":20,"rows":4,"delta_bytes":\#(delta)}"#.utf8))
    }

    private func firstRow(_ stream: KoreTerminalPaneStream) -> String {
        guard let grid = stream.render?.publish() ?? stream.render?.grid else { return "" }
        var text = grid.row(0).filter { $0.width > 0 }.map(\.text).joined()
        while text.hasSuffix(" ") { text.removeLast() }
        return text
    }

    func testSnapshotDataAndDuplicates() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        guard case .snapshot = stream.receive(try snapshotFrame(seq: 10, ansi: "ab")) else { return XCTFail() }
        guard case .duplicateData = stream.receive(data("XX", seq: 10)) else { return XCTFail("covered by the snapshot") }
        guard case .data = stream.receive(data("cd", seq: 12)) else { return XCTFail() }
        guard case .duplicateData = stream.receive(data("cd", seq: 12)) else { return XCTFail("repeated frame") }
        XCTAssertEqual(stream.duplicateFrames, 2)
        XCTAssertEqual(firstRow(stream), "abcd")
        XCTAssertEqual(stream.resumeSinceSeq, 12)
    }

    func testResumeDeltaIsAppliedOnceAndMovesTheWatermark() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.receive(try snapshotFrame(seq: 10, ansi: "ab"))
        stream.receive(ack(seq: 14, delta: 4))
        XCTAssertEqual(stream.resumeSinceSeq, 10, "held until the delta lands")
        guard case .data = stream.receive(data("cdef", seq: 14)) else { return XCTFail("the delta shares the ack's seq") }
        XCTAssertEqual(stream.resumeSinceSeq, 14)
        guard case .duplicateData = stream.receive(data("cdef", seq: 14)) else { return XCTFail() }
        XCTAssertEqual(firstRow(stream), "abcdef")
    }

    func testGapResetsUntilTheNextSnapshotAndResizeFollows() throws {
        let render = KoreTerminalPaneRenderState()
        let stream = KoreTerminalPaneStream(render: render)
        stream.receive(try snapshotFrame(seq: 10, ansi: "old"))
        let source = render.sourceID
        let gap = BinaryFrame(type: .termEvent, subID: 1, seq: 50, payload: Data(#"{"type":"seq_gap","seq":50}"#.utf8))
        guard case .gap = stream.receive(gap) else { return XCTFail() }
        XCTAssertNotEqual(render.sourceID, source)
        XCTAssertEqual(stream.resumeSinceSeq, 0, "a gap forces a full snapshot on resubscribe")
        stream.receive(data("lost", seq: 60))
        XCTAssertEqual(firstRow(stream), "", "nothing is drawn before the new snapshot")
        stream.receive(try snapshotFrame(seq: 60, ansi: "new"))
        XCTAssertEqual(firstRow(stream), "new")
        guard case .redundantGap = stream.receive(BinaryFrame(type: .termEvent, subID: 1, seq: 60,
                                                              payload: Data(#"{"type":"seq_gap","seq":60}"#.utf8)))
        else { return XCTFail("a gap covered by the snapshot changes nothing") }

        let resize = BinaryFrame(type: .termResize, subID: 1, seq: 0, payload: Data(#"{"cols":30,"rows":6,"pixel_w":0,"pixel_h":0}"#.utf8))
        guard case .resized(30, 6) = stream.receive(resize) else { return XCTFail() }
        XCTAssertEqual(render.cols, 30)
        XCTAssertEqual(render.rows, 6)
    }

    func testStreamWithoutEngineStillTracksPositions() throws {
        let stream = KoreTerminalPaneStream(render: nil)
        stream.receive(try snapshotFrame(seq: 5, ansi: "x"))
        stream.receive(data("y", seq: 6))
        XCTAssertEqual(stream.resumeSinceSeq, 6)
        XCTAssertFalse(stream.needsPublish)
    }

    private func event(_ type: String, seq: UInt64) -> BinaryFrame {
        BinaryFrame(type: .termEvent, subID: 1, seq: seq, payload: Data(#"{"type":"\#(type)","seq":\#(seq)}"#.utf8))
    }

    func testDataBeforeTheSnapshotIsHeldThenAppliedOnce() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.beginAttach()
        XCTAssertEqual(stream.receive(data("old", seq: 8)), .held(seq: 8))
        XCTAssertEqual(stream.receive(data("cd", seq: 12)), .held(seq: 12))
        XCTAssertEqual(stream.resumeSinceSeq, 0, "held data does not move the watermark")
        XCTAssertNil(stream.render?.publish(), "nothing is drawn before the snapshot")
        stream.receive(try snapshotFrame(seq: 10, ansi: "ab"))
        XCTAssertEqual(stream.heldFrameCount, 0)
        XCTAssertEqual(stream.resumeSinceSeq, 12)
        XCTAssertEqual(firstRow(stream), "abcd", "the frame inside the snapshot is dropped, the later one applied")
    }

    func testOverlappingFrameIsTrimmed() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.receive(try snapshotFrame(seq: 10, ansi: "ab"))
        stream.receive(data("cd", seq: 12))
        XCTAssertEqual(stream.receive(data("cdef", seq: 14)), .data(Data("ef".utf8)))
        XCTAssertEqual(stream.trimmedBytes, 2)
        XCTAssertEqual(firstRow(stream), "abcdef")
    }

    func testLiveDataBeforeTheResumeAckWaitsForTheDelta() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.receive(try snapshotFrame(seq: 10, ansi: "ab"))
        stream.beginAttach()
        // Live output on another tier overtakes the ack and its delta.
        XCTAssertEqual(stream.receive(data("gh", seq: 16)), .held(seq: 16))
        XCTAssertEqual(stream.resumeSinceSeq, 10)
        guard case .resumed = stream.receive(ack(seq: 14, delta: 4)) else { return XCTFail() }
        XCTAssertEqual(stream.heldFrameCount, 1, "still missing the delta")
        stream.receive(data("cdef", seq: 14))
        XCTAssertEqual(stream.heldFrameCount, 0)
        XCTAssertEqual(stream.resumeSinceSeq, 16)
        XCTAssertFalse(stream.needsResync)
        XCTAssertEqual(firstRow(stream), "abcdefgh")
    }

    func testUnfillableGapAsksForAResync() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.receive(try snapshotFrame(seq: 10, ansi: "ab"))
        XCTAssertEqual(stream.receive(data("zz", seq: 20)), .lost(seq: 20))
        XCTAssertTrue(stream.needsResync)
        XCTAssertEqual(stream.resumeSinceSeq, 10, "the watermark never skips missing bytes")
        stream.beginResync()
        XCTAssertFalse(stream.needsResync)
        XCTAssertEqual(stream.resumeSinceSeq, 0)
        stream.receive(try snapshotFrame(seq: 20, ansi: "fresh"))
        XCTAssertEqual(firstRow(stream), "fresh")
    }

    func testSessionWokenRestartsFromASnapshot() throws {
        let render = KoreTerminalPaneRenderState()
        let stream = KoreTerminalPaneStream(render: render)
        stream.receive(try snapshotFrame(seq: 500, ansi: "asleep"))
        let source = render.sourceID
        XCTAssertEqual(stream.receive(event("session_woken", seq: 0)), .woken)
        XCTAssertTrue(stream.needsResync)
        XCTAssertTrue(stream.needsFullSnapshot)
        XCTAssertNotEqual(render.sourceID, source)
        XCTAssertEqual(stream.receive(ack(seq: 3, delta: 0)), .ignoredResume, "no screen to resume")
        stream.beginResync()
        stream.receive(try snapshotFrame(seq: 3, ansi: "awake"))
        stream.receive(data("!", seq: 4))
        XCTAssertEqual(stream.resumeSinceSeq, 4, "positions restart from the new stream")
        XCTAssertEqual(firstRow(stream), "awake!")
    }

    func testHoldIsBounded() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.receive(try snapshotFrame(seq: 10, ansi: "ab"))
        stream.beginAttach()
        for i in 0...KoreTerminalPaneStream.maxHeldFrames {
            stream.receive(data("x", seq: UInt64(100 + i)))
        }
        XCTAssertEqual(stream.heldFrameCount, 0)
        XCTAssertTrue(stream.needsResync)
    }

    func testRestartForgetsThePosition() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.receive(try snapshotFrame(seq: 10, ansi: "ab"))
        stream.restart()
        XCTAssertEqual(stream.resumeSinceSeq, 0)
        XCTAssertTrue(stream.needsFullSnapshot)
        stream.receive(try snapshotFrame(seq: 2, ansi: "new boot"))
        XCTAssertEqual(firstRow(stream), "new boot")
    }

    private static func crc32(_ data: Data) -> UInt32 {
        var crc: UInt32 = 0xFFFF_FFFF
        for byte in data {
            crc ^= UInt32(byte)
            for _ in 0..<8 { crc = (crc >> 1) ^ (0xEDB8_8320 & (0 &- (crc & 1))) }
        }
        return ~crc
    }
}
