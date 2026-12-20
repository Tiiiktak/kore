import XCTest
import KoreProtocol
@testable import KoreTerminalCore

/// Chunking and pacing of sequenced input in `KoreTerminalStreamController`:
/// no `TERM_INPUT` above `maxInputChunkBytes`, a bounded number of frames
/// and bytes in flight, order kept across queueing and reconnects.
@MainActor
final class KoreInputFlowControllerTests: XCTestCase {
    private typealias Controller = KoreTerminalStreamController
    private let identity = KoreClientIdentity(clientID: "macos-flow-1")
    private var sockets: [FakeTerminalSocket] = []
    private var socket: FakeTerminalSocket { sockets.last! }
    private static let start = Data("\u{1B}[200~".utf8)
    private static let end = Data("\u{1B}[201~".utf8)

    private func makeController() -> Controller {
        sockets = []
        return Controller(identity: identity, clientKind: "macos", frameScheduler: ManualFrameScheduler(),
                          reconnectDelay: { _ in 0 }, heartbeatInterval: 3600, layoutRefreshInterval: 3600) { [unowned self] in
            let socket = FakeTerminalSocket()
            self.sockets.append(socket)
            return socket
        }
    }

    // MARK: Helpers

    private func waitUntil(_ what: String, timeout: TimeInterval = 10,
                           file: StaticString = #filePath, line: UInt = #line,
                           _ condition: () -> Bool) async {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() {
            if Date() > deadline { return XCTFail("timed out waiting for \(what)", file: file, line: line) }
            try? await Task.sleep(nanoseconds: 2_000_000)
        }
    }

    private func settle() async {
        for _ in 0..<20 { try? await Task.sleep(nanoseconds: 1_000_000) }
    }

    /// The welcome for the current connection: a resumed replay of the
    /// last one in the same boot, a new client otherwise.
    private func hello(bootID: String = "boot-1") -> KoreWebSocketEvent {
        guard let last = socket.hello, last.reconnectToken != nil else { return welcomeEvent(bootID: bootID) }
        return welcomeEvent(bootID: bootID, resumed: true, replayed: true, nextSeq: (last.lastSeq ?? 0) + 1)
    }

    private func subCount(_ socket: FakeTerminalSocket) -> Int {
        socket.calls.filter { if case .sub = $0 { return true } else { return false } }.count
    }

    /// Every `TERM_INPUT` recorded on `socket`, in wire order.
    private func inputs(_ socket: FakeTerminalSocket) -> [(seq: UInt64, bytes: Data)] {
        socket.calls.compactMap { if case let .input(_, seq, bytes) = $0 { return (seq, bytes) } else { return nil } }
    }

    private func sequenced(_ socket: FakeTerminalSocket) -> [(seq: UInt64, bytes: Data)] {
        inputs(socket).filter { $0.seq != 0 }
    }

    private func pendingSeqs(_ controller: Controller) -> [UInt64] {
        controller.panes["b1"]?.input.pending.map(\.clientSeq) ?? []
    }

    private func ack(_ seq: UInt64) {
        socket.emit(.text(#"{"t":"term_input_ack","id":"b1","client_seq":\#(seq),"ok":true}"#))
    }

    /// Connects, subscribes `b1` and applies a snapshot, with bracketed
    /// paste on or off.
    private func connectedPane(bracketed: Bool = false) async -> Controller {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        controller.start()
        await waitUntil("the socket to open") { sockets.last?.calls.contains(.open) == true }
        socket.emit(hello())
        await waitUntil("the subscription") { subCount(socket) == 1 }
        let sub = controller.panes["b1"]!.subID
        var modes = KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap
        if bracketed { modes |= KoreTerminalMode.bracketedPaste }
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, modeBits: modes)))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.needsFullSnapshot == false }
        if bracketed, Controller.usesEngine {
            // The engine takes its modes from the stream.
            let on = "\u{1B}[?2004h"
            socket.emit(.binary(BinaryFrame(type: .termData, subID: sub, seq: 10 + UInt64(on.utf8.count),
                                            payload: Data(on.utf8)).encode()))
        }
        await waitUntil("the paste mode") {
            controller.encodePaste(blockID: "b1", "a").starts(with: Self.start) == bracketed
        }
        return controller
    }

    /// Acks input on the current socket as it lands until the pane has
    /// nothing in flight or queued. Before each round of acks, checks that
    /// the pane is inside the paste window and that what the socket holds
    /// unacknowledged is exactly what the pane has in flight.
    private func drain(_ controller: Controller, acked: inout Set<UInt64>,
                       maxInFlight: Int = Controller.maxInFlightBulkInputs,
                       file: StaticString = #filePath, line: UInt = #line) async {
        for _ in 0..<10_000 {
            await waitUntil("the sends to land", file: file, line: line) { [acked] in
                Set(sequenced(socket).map(\.seq)).subtracting(acked) == Set(pendingSeqs(controller))
            }
            XCTAssertLessThanOrEqual(controller.inFlightInputCount(blockID: "b1"), maxInFlight, file: file, line: line)
            XCTAssertLessThanOrEqual(controller.inFlightInputBytes(blockID: "b1"), Controller.maxInFlightInputBytes,
                                     file: file, line: line)
            let open = pendingSeqs(controller)
            if open.isEmpty {
                XCTAssertEqual(controller.queuedInputCount(blockID: "b1"), 0, file: file, line: line)
                return
            }
            for seq in open { ack(seq) }
            acked.formUnion(open)
            await waitUntil("the acks", file: file, line: line) {
                Set(pendingSeqs(controller)).isDisjoint(with: open)
            }
        }
        XCTFail("the input never drained", file: file, line: line)
    }

    /// Payloads by `client_seq`, first copy of each; duplicates must match.
    private func unique(_ frames: [(seq: UInt64, bytes: Data)],
                        file: StaticString = #filePath, line: UInt = #line) -> [(seq: UInt64, bytes: Data)] {
        var bySeq: [UInt64: Data] = [:]
        for frame in frames where frame.seq != 0 {
            if let seen = bySeq[frame.seq] {
                XCTAssertEqual(seen, frame.bytes, "seq \(frame.seq) replayed with other bytes", file: file, line: line)
            } else {
                bySeq[frame.seq] = frame.bytes
            }
        }
        return bySeq.keys.sorted().map { ($0, bySeq[$0]!) }
    }

    private func assertConsecutive(_ seqs: [UInt64], file: StaticString = #filePath, line: UInt = #line) {
        guard let first = seqs.first else { return XCTFail("no sequenced input", file: file, line: line) }
        XCTAssertEqual(seqs, Array(first..<(first + UInt64(seqs.count))), "client_seq values are consecutive",
                       file: file, line: line)
    }

    private func snapshotFrame(subID: UInt16, seq: UInt64, modeBits: UInt32) -> Data {
        let json: [String: Any] = [
            "size": ["cols": 20, "rows": 4], "cursor": ["x": 2, "y": 0, "visible": true, "style": 0],
            "mode_bits": modeBits, "seq": seq, "scrollback_lines": 0, "viewport_ansi": "$ ",
        ]
        let body = try! JSONSerialization.data(withJSONObject: json)
        var payload = Data("KORESNP1".utf8)
        payload.append(0)
        var crc = Self.crc32(body).bigEndian
        payload.append(Data(bytes: &crc, count: 4))
        payload.append(body)
        return BinaryFrame(type: .termViewport, subID: subID, seq: seq, payload: payload).encode()
    }

    private static func crc32(_ data: Data) -> UInt32 {
        var crc: UInt32 = 0xFFFF_FFFF
        for byte in data {
            crc ^= UInt32(byte)
            for _ in 0..<8 { crc = (crc >> 1) ^ (0xEDB8_8320 & (0 &- (crc & 1))) }
        }
        return ~crc
    }

    /// Multibyte text of about `bytes` UTF-8 bytes, so chunk boundaries
    /// fall inside characters.
    private func multibyteText(bytes: Int) -> String {
        String(repeating: "中文", count: bytes / 6 + 1)
    }

    // MARK: Large pastes

    func testInputFlowTenMiBPasteIsChunkedAndPaced() async {
        await runLargePaste(bracketed: false)
    }

    func testInputFlowTenMiBBracketedPasteIsChunkedAndPaced() async {
        await runLargePaste(bracketed: true)
    }

    private func runLargePaste(bracketed: Bool, file: StaticString = #filePath, line: UInt = #line) async {
        let controller = await connectedPane(bracketed: bracketed)
        let text = multibyteText(bytes: 10 * 1024 * 1024)
        let expected = controller.encodePaste(blockID: "b1", text)
        XCTAssertGreaterThan(expected.count, 10 * 1024 * 1024, file: file, line: line)
        XCTAssertEqual(expected.starts(with: Self.start), bracketed, file: file, line: line)

        XCTAssertTrue(controller.sendPaste(blockID: "b1", text), file: file, line: line)
        XCTAssertLessThanOrEqual(controller.inFlightInputCount(blockID: "b1"), Controller.maxInFlightBulkInputs)
        XCTAssertLessThanOrEqual(controller.inFlightInputBytes(blockID: "b1"), Controller.maxInFlightInputBytes)
        XCTAssertGreaterThan(controller.queuedInputCount(blockID: "b1"), 0, "most of the paste waits for acks")
        XCTAssertEqual(controller.inFlightInputBytes(blockID: "b1") + controller.queuedInputBytes(blockID: "b1"),
                       expected.count)
        await waitUntil("the first window") { !sequenced(socket).isEmpty }
        await settle()
        let firstWindow = sequenced(socket)
        XCTAssertLessThanOrEqual(firstWindow.count, Controller.maxInFlightBulkInputs, "frames out before any ack")
        XCTAssertLessThanOrEqual(firstWindow.reduce(0) { $0 + $1.bytes.count }, Controller.maxInFlightInputBytes,
                                 "bytes out before any ack")

        var acked = Set<UInt64>()
        await drain(controller, acked: &acked, file: file, line: line)

        let sent = inputs(socket)
        XCTAssertFalse(sent.contains { $0.seq == 0 }, "every chunk is sequenced", file: file, line: line)
        XCTAssertGreaterThanOrEqual(sent.count, expected.count / Controller.maxInputChunkBytes, file: file, line: line)
        assertConsecutive(sent.map(\.seq), file: file, line: line)
        for chunk in sent {
            XCTAssertLessThanOrEqual(chunk.bytes.count, Controller.maxInputChunkBytes, file: file, line: line)
            XCTAssertNotNil(String(data: chunk.bytes, encoding: .utf8), "a chunk splits a character", file: file, line: line)
        }
        XCTAssertEqual(sent.map(\.bytes).reduce(into: Data()) { $0.append($1) }, expected,
                       "the paste arrives exactly once, in order", file: file, line: line)
        if bracketed {
            XCTAssertTrue(sent.first!.bytes.starts(with: Self.start), "start marker in the first chunk", file: file, line: line)
            XCTAssertTrue(sent.last!.bytes.suffix(Self.end.count) == Self.end, "end marker in the last chunk",
                          file: file, line: line)
            XCTAssertEqual(sent.filter { $0.bytes.range(of: Self.start) != nil }.count, 1, file: file, line: line)
            XCTAssertEqual(sent.filter { $0.bytes.range(of: Self.end) != nil }.count, 1, file: file, line: line)
        }
    }

    func testInputFlowKeyTypedDuringAPasteArrivesAfterTheLastChunk() async {
        let controller = await connectedPane(bracketed: true)
        let text = multibyteText(bytes: 2 * 1024 * 1024)
        let expected = controller.encodePaste(blockID: "b1", text)
        XCTAssertTrue(controller.sendPaste(blockID: "b1", text))
        XCTAssertTrue(controller.sendKey(blockID: "b1", KoreKeyEvent(key: .c, modifiers: .control, text: "c")))
        XCTAssertTrue(controller.sendTextInput(blockID: "b1", "z"))
        XCTAssertFalse(controller.sendInput(blockID: "b1", bytes: Data("m".utf8), sequenced: false),
                       "fire-and-forget input would overtake the queued paste")
        await waitUntil("the first window") { !sequenced(socket).isEmpty }
        await settle()
        XCTAssertFalse(inputs(socket).contains { $0.bytes == Data([0x03]) }, "the key waits behind the paste")

        var acked = Set<UInt64>()
        await drain(controller, acked: &acked)
        let sent = inputs(socket)
        assertConsecutive(sent.map(\.seq))
        XCTAssertEqual(Array(sent.suffix(2).map(\.bytes)), [Data([0x03]), Data("z".utf8)])
        XCTAssertEqual(sent.dropLast(2).map(\.bytes).reduce(into: Data()) { $0.append($1) }, expected)
        XCTAssertTrue(sent[sent.count - 3].bytes.suffix(Self.end.count) == Self.end,
                      "the key follows the paste's end marker")
    }

    /// Kitty keyboard: disambiguate (1) and report event types (2).
    private func enableKittyReportEvents(_ controller: Controller, flags: Int = 3) async {
        let sub = controller.panes["b1"]!.subID
        let kitty = "\u{1B}[>\(flags)u"
        socket.emit(.binary(BinaryFrame(type: .termData, subID: sub, seq: 10 + UInt64(kitty.utf8.count),
                                        payload: Data(kitty.utf8)).encode()))
        let release = KoreKeyEvent(action: .release, key: .a, text: "")
        await waitUntil("report-events") { !controller.encodeKey(blockID: "b1", release).isEmpty }
    }

    func testInputFlowDuringAPasteOnlyKittyRepeatReportsAreDropped() async throws {
        try XCTSkipUnless(Controller.usesEngine)
        let controller = await connectedPane()
        await enableKittyReportEvents(controller)
        let arrowRepeat = KoreKeyEvent(action: .repeat, key: .arrowRight, text: "")
        XCTAssertTrue(Controller.isKittyRepeatReport(controller.encodeKey(blockID: "b1", arrowRepeat)))
        let release = KoreKeyEvent(action: .release, key: .a, text: "")
        let releaseBytes = controller.encodeKey(blockID: "b1", release)
        // Committed IME text on an auto-repeat keyDown, and a text key repeat.
        let imeRepeat = KoreTextInputComposer.committedText("中", action: .repeat)
        let textRepeat = KoreKeyEvent(action: .repeat, key: .a, text: "a")
        let imeBytes = controller.encodeKey(blockID: "b1", imeRepeat)
        let textBytes = controller.encodeKey(blockID: "b1", textRepeat)

        // A paste larger than the low-water mark of chunks.
        let paste = String(repeating: "x", count: Controller.maxInputChunkBytes * (Controller.keyEventLowWater + 4))
        XCTAssertTrue(controller.sendPaste(blockID: "b1", paste))
        XCTAssertGreaterThanOrEqual(controller.panes["b1"]!.input.backlog, Controller.keyEventLowWater)
        XCTAssertTrue(controller.sendKey(blockID: "b1", KoreKeyEvent(action: .press, key: .a, text: "a")))
        XCTAssertFalse(controller.sendKey(blockID: "b1", arrowRepeat), "a repeat report behind a paste is dropped")
        XCTAssertTrue(controller.sendKey(blockID: "b1", imeRepeat), "committed IME text is never dropped")
        XCTAssertTrue(controller.sendKey(blockID: "b1", textRepeat), "a repeat that carries text is never dropped")
        XCTAssertTrue(controller.sendKey(blockID: "b1", release), "a release is never dropped")

        var acked = Set<UInt64>()
        await drain(controller, acked: &acked)
        let sent = inputs(socket)
        XCTAssertFalse(sent.contains { $0.seq == 0 }, "nothing overtook the paste")
        assertConsecutive(sent.map(\.seq))
        XCTAssertEqual(Array(sent.suffix(3).map(\.bytes)), [imeBytes, textBytes, releaseBytes],
                       "text and the release follow the press in order")
    }

    func testInputFlowReportAllTextRepeatsDuringAPasteAreKept() async throws {
        try XCTSkipUnless(Controller.usesEngine)
        for flags in [1 | 2 | 8, 1 | 2 | 8 | 16] {
            let controller = await connectedPane()
            defer { controller.stop() }
            await enableKittyReportEvents(controller, flags: flags)
            let textRepeat = KoreKeyEvent(action: .repeat, key: .a, text: "a")
            let bytes = controller.encodeKey(blockID: "b1", textRepeat)
            XCTAssertTrue(Controller.isKittyRepeatReport(bytes), "flags \(flags): a text key reports as CSI")
            let paste = String(repeating: "x", count: Controller.maxInputChunkBytes * (Controller.keyEventLowWater + 4))
            XCTAssertTrue(controller.sendPaste(blockID: "b1", paste))
            XCTAssertTrue(controller.sendKey(blockID: "b1", textRepeat), "flags \(flags): a text repeat is never dropped")

            var acked = Set<UInt64>()
            await drain(controller, acked: &acked)
            let sent = inputs(socket)
            XCTAssertEqual(sent.last?.bytes, bytes, "flags \(flags)")
            XCTAssertFalse(sent.contains { $0.seq == 0 }, "flags \(flags)")
            assertConsecutive(sent.map(\.seq))
        }
    }

    func testInputFlowKittyRepeatReportsBeyondTheLowWaterGoUnsequenced() async throws {
        try XCTSkipUnless(Controller.usesEngine)
        let controller = await connectedPane()
        await enableKittyReportEvents(controller)
        let arrowRepeat = KoreKeyEvent(action: .repeat, key: .arrowRight, text: "")
        for _ in 0..<300 { XCTAssertTrue(controller.sendKey(blockID: "b1", arrowRepeat)) }
        let release = KoreKeyEvent(action: .release, key: .arrowRight, text: "")
        XCTAssertTrue(controller.sendKey(blockID: "b1", release))
        await waitUntil("every key") { inputs(socket).count == 301 }

        let sent = inputs(socket)
        let low = Controller.keyEventLowWater
        XCTAssertTrue(sent.prefix(low).allSatisfy { $0.seq != 0 }, "reports up to the low-water mark are sequenced")
        XCTAssertTrue(sent[low..<300].allSatisfy { $0.seq == 0 }, "reports beyond it go out fire-and-forget")
        XCTAssertNotEqual(sent.last?.seq, 0, "a release is always sequenced")
        assertConsecutive(sequenced(socket).map(\.seq))
    }

    func testKittyRepeatReportRecognisesOnlyEventTypeTwo() {
        func r(_ s: String) -> Bool { Controller.isKittyRepeatReport(Data(s.utf8)) }
        XCTAssertTrue(r("\u{1B}[1;1:2C"))
        XCTAssertTrue(r("\u{1B}[97;1:2u"))
        XCTAssertTrue(r("\u{1B}[97;5:2;97u"))
        XCTAssertFalse(r("\u{1B}[97;1:3u"), "release")
        XCTAssertFalse(r("\u{1B}[97;1u"), "press")
        XCTAssertFalse(r("\u{1B}[C"))
        XCTAssertFalse(r("a"))
        XCTAssertFalse(r("\u{1B}[1;1:22C"))
    }

    // MARK: Reconnect and restart

    func testInputFlowInFlightAnswerResendsTheSameSeqInsteadOfDropping() async {
        let controller = await connectedPane()
        XCTAssertTrue(controller.sendTextInput(blockID: "b1", "a"))
        XCTAssertTrue(controller.sendTextInput(blockID: "b1", "b"))
        await waitUntil("both sent") { sequenced(socket).count == 2 }
        let first = sequenced(socket)[0].seq
        // The daemon is still writing an earlier copy of `first`.
        socket.emit(.text(#"{"t":"term_input_ack","id":"b1","client_seq":\#(first),"ok":false,"deduped":false,"error":"in_flight"}"#))
        await settle()
        XCTAssertEqual(pendingSeqs(controller), [first, first + 1], "in_flight input stays pending")
        XCTAssertNil(controller.panes["b1"]?.lastError, "in_flight is not shown as an error")
        // An ack of other input does not resend it: only the timer does.
        let before = sequenced(socket).count
        ack(first + 1)
        await settle()
        XCTAssertEqual(sequenced(socket).count, before, "no resend on an unrelated ack")
        await waitUntil("timer resend", timeout: 5) { sequenced(socket).filter { $0.seq == first }.count == 2 }
        XCTAssertEqual(sequenced(socket).last?.seq, first)
        XCTAssertEqual(sequenced(socket).last?.bytes, Data("a".utf8))
        ack(first)
        await waitUntil("acked") { pendingSeqs(controller).isEmpty }
    }

    /// The daemon answers `in_flight` to every copy (the original is stuck
    /// on a half-open old connection): the retries back off.
    func testInputFlowInFlightRetriesBackOff() async {
        let controller = await connectedPane()
        XCTAssertTrue(controller.sendTextInput(blockID: "b1", "a"))
        await waitUntil("sent") { sequenced(socket).count == 1 }
        let seq = sequenced(socket)[0].seq
        let start = ContinuousClock.now
        var answered = 0
        while ContinuousClock.now - start < .milliseconds(1600) {
            let copies = sequenced(socket).filter { $0.seq == seq }.count
            while answered < copies {
                socket.emit(.text(#"{"t":"term_input_ack","id":"b1","client_seq":\#(seq),"ok":false,"error":"in_flight"}"#))
                answered += 1
            }
            try? await Task.sleep(for: .milliseconds(10))
        }
        let copies = sequenced(socket).filter { $0.seq == seq }.count
        // 100 + 200 + 400 + 800 ms: the original and at most 4 retries.
        XCTAssertLessThanOrEqual(copies, 5, "retries back off instead of repeating every 100 ms")
        XCTAssertGreaterThanOrEqual(copies, 4)
        XCTAssertEqual(Controller.inputRetryDelay(attempt: 0), .milliseconds(100))
        XCTAssertEqual(Controller.inputRetryDelay(attempt: 3), .milliseconds(800))
        XCTAssertEqual(Controller.inputRetryDelay(attempt: 20), Controller.inputRetryMaxDelay)
        ack(seq)
        await waitUntil("acked") { pendingSeqs(controller).isEmpty }
    }

    /// A new subscription replays every pending item, so retries from the
    /// old connection must not send it a second time.
    func testInputFlowInFlightRetryDoesNotOutliveItsConnection() async {
        let controller = await connectedPane()
        XCTAssertTrue(controller.sendTextInput(blockID: "b1", "a"))
        await waitUntil("sent") { sequenced(socket).count == 1 }
        let seq = sequenced(socket)[0].seq
        socket.emit(.text(#"{"t":"term_input_ack","id":"b1","client_seq":\#(seq),"ok":false,"error":"in_flight"}"#))
        await settle()
        socket.finish()
        await waitUntil("the new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello())
        await waitUntil("the replay") { sequenced(socket).count >= 1 }
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(sequenced(socket).filter { $0.seq == seq }.count, 1, "only the replay, no stale retry")
        ack(seq)
        await waitUntil("acked") { pendingSeqs(controller).isEmpty }
    }

    func testInputFlowInFlightForUnknownInputIsNotAnError() async {
        let controller = await connectedPane()
        socket.emit(.text(#"{"t":"term_input_ack","id":"b1","client_seq":999,"ok":false,"error":"in_flight"}"#))
        await settle()
        XCTAssertNil(controller.panes["b1"]?.lastError)
    }

    func testInputFlowReconnectMidPasteReplaysInFlightChunksThenContinues() async {
        let controller = await connectedPane(bracketed: true)
        let text = multibyteText(bytes: 3 * 1024 * 1024)
        let expected = controller.encodePaste(blockID: "b1", text)
        XCTAssertTrue(controller.sendPaste(blockID: "b1", text))
        await waitUntil("the first window") { sequenced(socket).count == controller.inFlightInputCount(blockID: "b1") }
        let firstWindow = sequenced(socket)
        XCTAssertGreaterThan(firstWindow.count, 5)
        for chunk in firstWindow.prefix(5) { ack(chunk.seq) }
        var acked = Set(firstWindow.prefix(5).map(\.seq))
        await waitUntil("the acks") { Set(pendingSeqs(controller)).isDisjoint(with: acked) }
        await waitUntil("the refill") {
            Set(sequenced(socket).map(\.seq)).subtracting(acked) == Set(pendingSeqs(controller))
        }
        let inFlight = controller.panes["b1"]!.input.pending
        let oldSocket = socket

        oldSocket.finish()
        await waitUntil("the new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello())
        await waitUntil("the replay") { sequenced(socket).count >= inFlight.count }
        let replayed = sequenced(socket).prefix(inFlight.count)
        XCTAssertEqual(replayed.map(\.seq), inFlight.map(\.clientSeq), "in-flight chunks replay with their own seqs")
        XCTAssertEqual(replayed.map(\.bytes), inFlight.map(\.bytes))

        await drain(controller, acked: &acked)
        let all = unique(inputs(oldSocket) + inputs(socket))
        assertConsecutive(all.map(\.seq))
        XCTAssertTrue((inputs(oldSocket) + inputs(socket)).allSatisfy { $0.bytes.count <= Controller.maxInputChunkBytes })
        XCTAssertEqual(all.map(\.bytes).reduce(into: Data()) { $0.append($1) }, expected,
                       "the paste arrives exactly once across the reconnect")
    }

    func testInputFlowDaemonRestartDiscardsQueuedInput() async {
        let controller = await connectedPane()
        XCTAssertTrue(controller.sendPaste(blockID: "b1", multibyteText(bytes: 3 * 1024 * 1024)))
        await waitUntil("the first window") { !sequenced(socket).isEmpty }
        XCTAssertGreaterThan(controller.queuedInputCount(blockID: "b1"), 0)

        socket.finish()
        await waitUntil("the new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello(bootID: "boot-2"))
        await waitUntil("the subscription") { subCount(socket) == 1 }
        await settle()
        XCTAssertTrue(inputs(socket).isEmpty, "input for the old boot is neither replayed nor continued")
        XCTAssertEqual(controller.inFlightInputCount(blockID: "b1"), 0)
        XCTAssertEqual(controller.queuedInputCount(blockID: "b1"), 0)
        XCTAssertEqual(controller.queuedInputBytes(blockID: "b1"), 0)
    }

    // MARK: The frame limit

    func testInputFlowOversizedSendInputIsChunkedAndFireAndForgetIsRefused() async {
        let controller = await connectedPane()
        let limit = Controller.maxInputChunkBytes
        XCTAssertFalse(controller.sendInput(blockID: "b1", bytes: Data(repeating: 0x61, count: limit + 1), sequenced: false),
                       "fire-and-forget input above the frame limit is refused")
        XCTAssertTrue(controller.sendInput(blockID: "b1", bytes: Data(repeating: 0x62, count: limit), sequenced: false))
        await waitUntil("the fire-and-forget input") { inputs(socket).count == 1 }
        XCTAssertEqual(inputs(socket).first?.bytes.count, limit)

        // Large dictation through the generic path.
        let dictation = Data(multibyteText(bytes: 5 * limit + 7).utf8)
        XCTAssertTrue(controller.sendInput(blockID: "b1", bytes: dictation))
        XCTAssertTrue(controller.panes["b1"]!.input.pending.allSatisfy { $0.bytes.count <= limit },
                      "pending never holds an item above the limit")
        XCTAssertTrue(controller.panes["b1"]!.input.outgoing.allSatisfy { $0.bytes.count <= limit })
        var acked = Set<UInt64>()
        await drain(controller, acked: &acked)
        let chunks = sequenced(socket)
        XCTAssertGreaterThan(chunks.count, 5)
        XCTAssertTrue(chunks.allSatisfy { $0.bytes.count <= limit && String(data: $0.bytes, encoding: .utf8) != nil })
        assertConsecutive(chunks.map(\.seq))
        XCTAssertEqual(chunks.map(\.bytes).reduce(into: Data()) { $0.append($1) }, dictation)
    }

    // MARK: Bounded pending (key repeat)

    func testInputFlowLegacyKeyRepeatsAreTextAndAllDelivered() async {
        let controller = await connectedPane()
        let repeatKey = KoreKeyEvent(action: .repeat, key: .a, text: "a")
        for _ in 0..<300 {
            XCTAssertTrue(controller.sendKey(blockID: "b1", repeatKey), "a text repeat is never dropped")
            XCTAssertLessThanOrEqual(controller.inFlightInputCount(blockID: "b1"), Controller.maxInFlightInputs)
        }
        XCTAssertTrue(controller.sendKey(blockID: "b1", KoreKeyEvent(key: .b, text: "b")))

        var acked = Set<UInt64>()
        await drain(controller, acked: &acked, maxInFlight: Controller.maxInFlightInputs)
        let sent = inputs(socket)
        XCTAssertEqual(sent.count, 301)
        XCTAssertTrue(sent.allSatisfy { $0.seq != 0 }, "every repeat is sequenced, so it survives a reconnect")
        XCTAssertEqual(sent.last?.bytes, Data("b".utf8))
        assertConsecutive(sent.map(\.seq))
        XCTAssertEqual(acked.count, 301)
    }

    func testInputFlowPressesBeyondTheCapWaitInTheQueue() async {
        let controller = await connectedPane()
        let cap = Controller.maxInFlightInputs
        for _ in 0..<300 {
            XCTAssertTrue(controller.sendKey(blockID: "b1", KoreKeyEvent(key: .a, text: "a")), "a press is never dropped")
            XCTAssertLessThanOrEqual(controller.inFlightInputCount(blockID: "b1"), cap)
        }
        XCTAssertEqual(controller.inFlightInputCount(blockID: "b1"), cap)
        XCTAssertEqual(controller.queuedInputCount(blockID: "b1"), 300 - cap)
        await waitUntil("the window") { inputs(socket).count == cap }
        await settle()
        XCTAssertEqual(inputs(socket).count, cap, "nothing beyond the cap is on the wire")

        var acked = Set<UInt64>()
        await drain(controller, acked: &acked, maxInFlight: cap)
        let sent = inputs(socket)
        XCTAssertEqual(sent.count, 300)
        XCTAssertTrue(sent.allSatisfy { $0.seq != 0 })
        assertConsecutive(sent.map(\.seq))
    }
}
