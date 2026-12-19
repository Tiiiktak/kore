import Foundation
import XCTest
@testable import KoreProtocol

final class TerminalTests: XCTestCase {
    func testIdentityValidationAndPersistenceShape() {
        XCTAssertTrue(KoreClientIdentity.isValidClientID("mac-8f3a_1.0"))
        XCTAssertFalse(KoreClientIdentity.isValidClientID(""))
        XCTAssertFalse(KoreClientIdentity.isValidClientID("bad id"))
        XCTAssertFalse(KoreClientIdentity.isValidClientID(String(repeating: "a", count: 129)))
        let generated = KoreClientIdentity.generate(kind: "macos")
        XCTAssertTrue(generated.clientID.hasPrefix("mac-"))
        XCTAssertTrue(KoreClientIdentity.isValidClientID(generated.clientID))
    }

    func testInputQueueRetriesUntilAckAndHandlesDuplicates() {
        var state = KoreInputTrackingState()
        guard let first = state.enqueue(Data("a".utf8)) else { return XCTFail("missing tracked input") }
        guard let second = state.enqueue(Data("b".utf8)) else { return XCTFail("missing tracked input") }
        XCTAssertEqual(first.clientSeq, 1)
        XCTAssertEqual(second.clientSeq, 2)
        XCTAssertEqual(state.pending.count, 2)
        XCTAssertEqual(state.acknowledge(2), .accepted(deduped: false))
        XCTAssertEqual(state.pending.map(\.clientSeq), [1])
        XCTAssertEqual(state.acknowledge(99), .unknownSequence)
        XCTAssertEqual(state.acknowledge(1), .accepted(deduped: false))
        XCTAssertTrue(state.pending.isEmpty)
        XCTAssertNil(state.enqueue(Data("x".utf8), sequenced: false))
    }

    func testGapAlreadyCoveredBySnapshotKeepsScreen() {
        var state = KoreTerminalSyncState()
        // seq_gap, snapshot, then the same seq_gap repeated after the snapshot
        XCTAssertTrue(state.observeGap(seq: 500))
        state.observeViewport(seq: 500)
        XCTAssertFalse(state.observeGap(seq: 500), "a gap covered by the snapshot must not wipe it")
        XCTAssertFalse(state.needsFullSnapshot)
        XCTAssertEqual(state.resumeSinceSeq, 500)
        // a later gap still forces a fresh snapshot
        XCTAssertTrue(state.observeGap(seq: 900))
        XCTAssertEqual(state.resumeSinceSeq, 0)
    }

    func testGapRequiresFullSnapshotAndBootChangeResetsWatermark() {
        var state = KoreTerminalSyncState()
        XCTAssertEqual(state.resumeSinceSeq, 0)
        state.observeViewport(seq: 42)
        XCTAssertEqual(state.resumeSinceSeq, 42)
        state.observeGap(seq: 100)
        XCTAssertTrue(state.needsFullSnapshot)
        XCTAssertEqual(state.resumeSinceSeq, 0)
        state.observeViewport(seq: 100)
        XCTAssertFalse(state.needsFullSnapshot)
        state.observeData(seq: 120)
        XCTAssertEqual(state.lastAppliedSeq, 120)
        XCTAssertTrue(state.observeHello(bootID: "boot_1"))
        XCTAssertEqual(state.lastAppliedSeq, 0)
        XCTAssertTrue(state.needsFullSnapshot)
        XCTAssertFalse(state.observeHello(bootID: "boot_1"))
        state.observeViewport(seq: 9)
        XCTAssertTrue(state.observeHello(bootID: "boot_2"))
        XCTAssertEqual(state.bootID, "boot_2")
        XCTAssertEqual(state.lastAppliedSeq, 0)
        XCTAssertTrue(state.needsFullSnapshot)
    }

    func testResumeAckWithDeltaWaitsForTheDeltaData() {
        var state = KoreTerminalSyncState()
        state.observeViewport(seq: 100)
        state.observeResumeAck(seq: 160, deltaBytes: 60)
        XCTAssertEqual(state.lastAppliedSeq, 100, "the watermark must not pass the unapplied delta")
        XCTAssertEqual(state.pendingResumeSeq, 160)
        XCTAssertEqual(state.resumeSinceSeq, 100, "a reconnect now resumes from before the delta")

        // The delta arrives with the ack's seq and is applied, not dropped.
        XCTAssertTrue(state.observeData(seq: 160))
        XCTAssertEqual(state.lastAppliedSeq, 160)
        XCTAssertNil(state.pendingResumeSeq)
        XCTAssertTrue(state.observeData(seq: 170))
        XCTAssertEqual(state.resumeSinceSeq, 170)
    }

    func testResumeAckWithoutDeltaAdvancesAtOnce() {
        var state = KoreTerminalSyncState()
        state.observeViewport(seq: 100)
        state.observeResumeAck(seq: 160, deltaBytes: 0)
        XCTAssertEqual(state.lastAppliedSeq, 160)
        XCTAssertNil(state.pendingResumeSeq)
        XCTAssertFalse(state.observeData(seq: 160), "nothing at the watermark is still to come")
        XCTAssertTrue(state.observeData(seq: 161))

        // Older daemons omit delta_bytes: keep waiting for data.
        state.observeResumeAck(seq: 200, deltaBytes: nil)
        XCTAssertEqual(state.lastAppliedSeq, 161)
        XCTAssertEqual(state.pendingResumeSeq, 200)
        // A stale ack behind the watermark changes nothing.
        state.observeData(seq: 200)
        state.observeResumeAck(seq: 150, deltaBytes: 5)
        XCTAssertEqual(state.lastAppliedSeq, 200)
        XCTAssertNil(state.pendingResumeSeq)
    }

    func testDataAlreadyCoveredIsDropped() {
        var state = KoreTerminalSyncState()
        state.observeViewport(seq: 50)
        XCTAssertFalse(state.observeData(seq: 40), "bytes inside the snapshot")
        XCTAssertFalse(state.observeData(seq: 50))
        XCTAssertTrue(state.observeData(seq: 60))
        XCTAssertFalse(state.observeData(seq: 60), "a repeated frame")
        XCTAssertTrue(state.observeData(seq: 0), "untracked data is always applied")
        XCTAssertEqual(state.lastAppliedSeq, 60)
    }

    func testResumeAckPayloadDecoding() throws {
        let ack = try JSONDecoder().decode(KoreResumeAck.self, from: Data(#"{"resumed":true,"cols":80,"rows":24,"delta_bytes":12}"#.utf8))
        XCTAssertEqual(ack.cols, 80)
        XCTAssertEqual(ack.rows, 24)
        XCTAssertEqual(ack.deltaBytes, 12)
        let old = try JSONDecoder().decode(KoreResumeAck.self, from: Data(#"{"resumed":true,"cols":80,"rows":24}"#.utf8))
        XCTAssertNil(old.deltaBytes)
    }

    func testScrollbackStateMergesPagesDeduplicatesAndPaginatesToOldestLine() {
        var state = KoreScrollbackState()
        XCTAssertTrue(state.isEmpty)
        XCTAssertTrue(state.hasMore)

        // Initial page requests from the end of the available history.
        XCTAssertEqual(state.beginLoadPage(), 0)
        XCTAssertTrue(state.isLoadingPage)
        XCTAssertNil(state.beginLoadPage(), "a page request must be deduplicated while in flight")
        state.cancelLoadPage()

        // First page at lines 8..<10, then an older page 3..<8.
        XCTAssertTrue(state.merge(KoreScrollbackChunk(startLine: 8, totalLines: 10, lines: ["l8", "l9"])))
        XCTAssertEqual(state.orderedLines, ["l8", "l9"])
        XCTAssertEqual(state.oldestLoadedLine, 8)
        XCTAssertTrue(state.hasMore)
        XCTAssertFalse(state.isLoadingPage)

        // Overlapping lines merge idempotently and the oldest index advances.
        XCTAssertTrue(state.merge(KoreScrollbackChunk(startLine: 3, totalLines: 10, lines: ["l3", "l4", "l5", "l6", "l7"])))
        XCTAssertFalse(state.merge(KoreScrollbackChunk(startLine: 3, totalLines: 10, lines: ["l3", "l4", "l5", "l6", "l7"])))
        XCTAssertEqual(state.orderedLines, ["l3", "l4", "l5", "l6", "l7", "l8", "l9"])
        XCTAssertEqual(state.oldestLoadedLine, 3)

        XCTAssertEqual(state.beginLoadPage(), 3)
        state.cancelLoadPage()
        XCTAssertTrue(state.merge(KoreScrollbackChunk(startLine: 0, totalLines: 10, lines: ["l0", "l1", "l2"])))
        XCTAssertEqual(state.oldestLoadedLine, 0)
        XCTAssertFalse(state.hasMore)
        XCTAssertNil(state.beginLoadPage(), "no more pages once the first line is loaded")

        state.reset()
        XCTAssertTrue(state.isEmpty)
        XCTAssertTrue(state.hasMore)
        XCTAssertNil(state.oldestLoadedLine)
    }
}
