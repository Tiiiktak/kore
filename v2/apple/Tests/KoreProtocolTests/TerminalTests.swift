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

    func testGapAtALowerSeqIsNotTakenAsCovered() {
        var state = KoreTerminalSyncState()
        state.observeViewport(seq: 500)
        XCTAssertTrue(state.observeGap(seq: 20), "the stream restarted below the snapshot")
        XCTAssertTrue(state.needsFullSnapshot)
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
        state.observeData(seq: 120, length: 20)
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

    func testDataBeforeTheFirstSnapshotIsNotCounted() {
        var state = KoreTerminalSyncState()
        XCTAssertEqual(state.observeData(seq: 30, length: 30), .awaitingSnapshot)
        XCTAssertEqual(state.lastAppliedSeq, 0, "dropped bytes must not move the watermark")
        state.observeViewport(seq: 50)
        XCTAssertEqual(state.observeData(seq: 60, length: 10), .apply(dropPrefix: 0))
        state.observeGap(seq: 70)
        XCTAssertEqual(state.observeData(seq: 80, length: 10), .awaitingSnapshot)
        XCTAssertEqual(state.resumeSinceSeq, 0)
    }

    func testDataContinuity() {
        var state = KoreTerminalSyncState()
        state.observeViewport(seq: 50)
        XCTAssertEqual(state.observeData(seq: 40, length: 10), .duplicate, "inside the snapshot")
        XCTAssertEqual(state.observeData(seq: 50, length: 5), .duplicate)
        XCTAssertEqual(state.observeData(seq: 60, length: 10), .apply(dropPrefix: 0))
        XCTAssertEqual(state.observeData(seq: 60, length: 10), .duplicate, "a repeated frame")
        XCTAssertEqual(state.observeData(seq: 66, length: 10), .apply(dropPrefix: 4), "overlap is trimmed")
        XCTAssertEqual(state.lastAppliedSeq, 66)
        XCTAssertEqual(state.observeData(seq: 90, length: 10), .gap, "bytes 66..<80 are missing")
        XCTAssertEqual(state.lastAppliedSeq, 66, "a gap does not move the watermark")
        XCTAssertEqual(state.observeData(seq: 0, length: 3), .apply(dropPrefix: 0), "untracked data is applied")
        XCTAssertEqual(state.lastAppliedSeq, 66)
    }

    func testWokenSessionNeedsAFullSnapshot() {
        var state = KoreTerminalSyncState()
        state.observeViewport(seq: 5_000)
        state.observeWoken()
        XCTAssertTrue(state.needsFullSnapshot)
        XCTAssertEqual(state.resumeSinceSeq, 0)
        // The woken shell counts from 0 again; after the new snapshot its
        // output must be applied, not dropped as covered by 5000.
        state.observeViewport(seq: 12)
        XCTAssertEqual(state.observeData(seq: 48, length: 36), .apply(dropPrefix: 0))
    }

    func testResumeAckWithDeltaWaitsForTheDeltaData() {
        var state = KoreTerminalSyncState()
        state.observeViewport(seq: 100)
        XCTAssertTrue(state.observeResumeAck(seq: 160, deltaBytes: 60))
        XCTAssertEqual(state.lastAppliedSeq, 100, "the watermark must not pass the unapplied delta")
        XCTAssertEqual(state.pendingResumeSeq, 160)
        XCTAssertEqual(state.resumeSinceSeq, 100, "a reconnect now resumes from before the delta")
        XCTAssertEqual(state.observeData(seq: 160, length: 60), .apply(dropPrefix: 0))
        XCTAssertEqual(state.lastAppliedSeq, 160)
        XCTAssertNil(state.pendingResumeSeq)
        XCTAssertEqual(state.observeData(seq: 170, length: 10), .apply(dropPrefix: 0))
        XCTAssertEqual(state.resumeSinceSeq, 170)
    }

    func testResumeAckWithoutDeltaAdvancesAtOnce() {
        var state = KoreTerminalSyncState()
        state.observeViewport(seq: 100)
        state.observeResumeAck(seq: 160, deltaBytes: 0)
        XCTAssertEqual(state.lastAppliedSeq, 160)
        XCTAssertNil(state.pendingResumeSeq)
        XCTAssertEqual(state.observeData(seq: 160, length: 60), .duplicate, "nothing at the watermark is still to come")
        XCTAssertEqual(state.observeData(seq: 161, length: 1), .apply(dropPrefix: 0))
        // Older daemons omit delta_bytes: keep waiting for data.
        state.observeResumeAck(seq: 200, deltaBytes: nil)
        XCTAssertEqual(state.lastAppliedSeq, 161)
        XCTAssertEqual(state.pendingResumeSeq, 200)
        // A stale ack behind the watermark changes nothing.
        state.observeData(seq: 200, length: 39)
        state.observeResumeAck(seq: 150, deltaBytes: 5)
        XCTAssertEqual(state.lastAppliedSeq, 200)
        XCTAssertNil(state.pendingResumeSeq)
    }

    func testResumeAckIsIgnoredWhileASnapshotIsNeeded() {
        var state = KoreTerminalSyncState()
        XCTAssertFalse(state.observeResumeAck(seq: 300, deltaBytes: 0))
        XCTAssertTrue(state.needsFullSnapshot, "an ack must not unlock a pane that has no screen")
        XCTAssertEqual(state.lastAppliedSeq, 0)
    }

    func testInputCounterCanContinue() {
        var input = KoreInputTrackingState(nextClientSeq: 41)
        XCTAssertEqual(input.enqueue(Data("x".utf8))?.clientSeq, 41)
        XCTAssertEqual(input.nextClientSeq, 42)
        XCTAssertEqual(KoreInputTrackingState(nextClientSeq: 0).nextClientSeq, 1)
    }

    func testEmptyAltScreenPageKeepsPaging() throws {
        var state = KoreScrollbackState()
        _ = state.beginLoadPage()
        let empty = try JSONDecoder().decode(KoreScrollbackChunk.self, from: Data(#"{"start_line":0,"total_lines":0,"lines":[]}"#.utf8))
        XCTAssertFalse(state.merge(empty))
        XCTAssertTrue(state.hasMore)
        XCTAssertFalse(state.isLoadingPage)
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

    func testInFlightKeepsTheInputAndQueuesItForRetry() {
        var state = KoreInputTrackingState()
        state.queue(Data("a".utf8), bulk: false)
        state.queue(Data("b".utf8), bulk: false)
        let sent = state.takeSendable()
        XCTAssertEqual(sent.map(\.clientSeq), [1, 2])
        XCTAssertEqual(state.reject(1, error: "in_flight"), .retryLater)
        XCTAssertEqual(state.pending.map(\.clientSeq), [1, 2], "an in_flight input is never dropped")
        XCTAssertEqual(state.awaitingRetry, [1])
        XCTAssertEqual(state.reject(1, error: "in_flight"), .retryLater)
        XCTAssertEqual(state.awaitingRetry, [1], "listed once")
        XCTAssertEqual(state.takeRetries().map(\.clientSeq), [1])
        XCTAssertTrue(state.awaitingRetry.isEmpty)
        XCTAssertEqual(state.retrying, [1], "sent again, but not answered yet")
        XCTAssertEqual(state.acknowledge(1), .accepted(deduped: false))
        XCTAssertTrue(state.retrying.isEmpty)
        XCTAssertEqual(state.reject(2, error: "block not found"), .rejected("block not found"))
        XCTAssertTrue(state.pending.isEmpty, "other errors still drop the input")
    }

    func testAckClearsARetryAndDiscardClearsAll() {
        var state = KoreInputTrackingState()
        state.queue(Data("a".utf8), bulk: false)
        _ = state.takeSendable()
        _ = state.reject(1, error: "in_flight")
        XCTAssertEqual(state.acknowledge(1), .accepted(deduped: false))
        XCTAssertTrue(state.awaitingRetry.isEmpty)
        state.queue(Data("b".utf8), bulk: false)
        _ = state.takeSendable()
        _ = state.reject(2, error: "in_flight")
        state.discardPending()
        XCTAssertTrue(state.awaitingRetry.isEmpty)
        XCTAssertTrue(state.retrying.isEmpty)
        XCTAssertTrue(state.takeRetries().isEmpty)
    }

    func testInFlightForInputNoLongerPendingIsIgnored() {
        var state = KoreInputTrackingState()
        state.queue(Data("a".utf8), bulk: false)
        _ = state.takeSendable()
        XCTAssertEqual(state.acknowledge(1), .accepted(deduped: false))
        XCTAssertEqual(state.reject(1, error: "in_flight"), .unknownSequence, "a late duplicate answer")
        XCTAssertEqual(state.reject(9, error: "in_flight"), .unknownSequence)
        XCTAssertTrue(state.retrying.isEmpty)
    }

    func testAnotherErrorEndsARetryAndClearRetriesForgetsAll() {
        var state = KoreInputTrackingState()
        state.queue(Data("a".utf8), bulk: false)
        state.queue(Data("b".utf8), bulk: false)
        _ = state.takeSendable()
        _ = state.reject(1, error: "in_flight")
        _ = state.reject(2, error: "in_flight")
        XCTAssertEqual(state.reject(1, error: "block not found"), .rejected("block not found"))
        XCTAssertEqual(state.retrying, [2])
        XCTAssertEqual(state.awaitingRetry, [2])
        state.clearRetries()
        XCTAssertTrue(state.retrying.isEmpty)
        XCTAssertTrue(state.awaitingRetry.isEmpty)
        XCTAssertEqual(state.pending.map(\.clientSeq), [2], "clearing retries keeps the input")
    }
}
