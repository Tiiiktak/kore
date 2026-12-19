import Foundation
import XCTest
@testable import KoreProtocol

/// The send queue and window of `KoreInputTrackingState`, and the UTF-8
/// safe splitter used for large input.
final class KoreInputFlowTrackingStateTests: XCTestCase {
    func testSplitNeverCutsInsideAUTF8Sequence() {
        let text = String(repeating: "中文é😀a", count: 5_000)
        let data = Data(text.utf8)
        for size in [4, 5, 7, 64, 1_000, 65_536] {
            let pieces = KoreInputTrackingState.splitUTF8(data, maxBytes: size)
            XCTAssertEqual(pieces.reduce(Data(), +), data, "size \(size)")
            for piece in pieces {
                XCTAssertLessThanOrEqual(piece.count, size)
                XCTAssertNotNil(String(data: piece, encoding: .utf8), "size \(size): a piece splits a character")
            }
        }
    }

    func testSplitEdgeCases() {
        XCTAssertEqual(KoreInputTrackingState.splitUTF8(Data(), maxBytes: 4), [])
        XCTAssertEqual(KoreInputTrackingState.splitUTF8(Data("abcd".utf8), maxBytes: 4), [Data("abcd".utf8)])
        XCTAssertEqual(KoreInputTrackingState.splitUTF8(Data("abcde".utf8), maxBytes: 2),
                       [Data("ab".utf8), Data("cd".utf8), Data("e".utf8)])
        // Continuation bytes only (not UTF-8): cut at the limit rather than loop.
        let junk = Data(repeating: 0x80, count: 10)
        XCTAssertEqual(KoreInputTrackingState.splitUTF8(junk, maxBytes: 4).map(\.count), [4, 4, 2])
        // A slice whose indices do not start at zero.
        let slice = Data("xx中文".utf8).dropFirst(2)
        XCTAssertEqual(KoreInputTrackingState.splitUTF8(slice, maxBytes: 4), [Data("中".utf8), Data("文".utf8)])
    }

    func testTakeSendableKeepsOrderAndAllocatesSequencesOnSend() {
        var state = KoreInputTrackingState(nextClientSeq: 10)
        state.queue(Data("a".utf8))
        state.queue(Data("b".utf8))
        XCTAssertEqual(state.nextClientSeq, 10, "queueing allocates nothing")
        XCTAssertEqual(state.backlog, 2)
        XCTAssertEqual(state.queuedBytes, 2)
        let sent = state.takeSendable()
        XCTAssertEqual(sent, [KorePendingInput(clientSeq: 10, bytes: Data("a".utf8)),
                              KorePendingInput(clientSeq: 11, bytes: Data("b".utf8))])
        XCTAssertEqual(state.pending, sent)
        XCTAssertTrue(state.outgoing.isEmpty)
        XCTAssertEqual(state.inFlightBytes, 2)
        XCTAssertEqual(state.takeSendable(), [], "nothing queued")
    }

    func testCountWindowsForBulkAndOtherInput() {
        let window = KoreInputWindow(maxInFlight: 8, maxBulkInFlight: 3, maxInFlightBytes: 1 << 20)
        var state = KoreInputTrackingState()
        for _ in 0..<5 { state.queue(Data("p".utf8), bulk: true) }
        state.queue(Data("k".utf8))
        XCTAssertEqual(state.takeSendable(window: window).count, 3, "bulk stops at its own limit")
        XCTAssertEqual(state.outgoing.count, 3, "the key waits behind the bulk items")
        XCTAssertEqual(state.acknowledge(1), .accepted(deduped: false))
        XCTAssertEqual(state.takeSendable(window: window).map(\.clientSeq), [4])
        for seq: UInt64 in [2, 3, 4] { _ = state.acknowledge(seq) }
        XCTAssertEqual(state.takeSendable(window: window).map(\.clientSeq), [5, 6], "the last bulk item, then the key")

        var keys = KoreInputTrackingState()
        for _ in 0..<12 { keys.queue(Data("k".utf8)) }
        XCTAssertEqual(keys.takeSendable(window: window).count, 8, "other input uses the full window")
        XCTAssertEqual(keys.outgoing.count, 4)
    }

    func testByteWindowAlwaysLetsOneItemThrough() {
        let window = KoreInputWindow(maxInFlight: 100, maxBulkInFlight: 100, maxInFlightBytes: 10)
        var state = KoreInputTrackingState()
        state.queue(Data(count: 6), bulk: true)
        state.queue(Data(count: 4), bulk: true)
        state.queue(Data(count: 1), bulk: true)
        XCTAssertEqual(state.takeSendable(window: window).count, 2, "6 + 4 fits 10; one more byte does not")
        XCTAssertEqual(state.inFlightBytes, 10)

        var big = KoreInputTrackingState()
        big.queue(Data(count: 50))
        big.queue(Data(count: 1))
        XCTAssertEqual(big.takeSendable(window: window).map(\.bytes.count), [50], "an item over the byte window goes alone")
    }

    func testDiscardDropsInFlightAndQueuedInput() {
        var state = KoreInputTrackingState()
        state.queue(Data("a".utf8))
        _ = state.takeSendable()
        state.queue(Data("b".utf8))
        state.discardPending(reason: "daemon_restarted")
        XCTAssertTrue(state.pending.isEmpty)
        XCTAssertTrue(state.outgoing.isEmpty)
        XCTAssertEqual(state.nextClientSeq, 2, "the counter keeps going")
    }
}
