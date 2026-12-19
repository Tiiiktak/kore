import XCTest
import KoreProtocol
@testable import KoreTerminalCore

/// One scripted connection: records every call and lets the test push
/// server events.
final class FakeTerminalSocket: KoreTerminalSocket, @unchecked Sendable {
    enum Call: Equatable {
        case bind(String)
        case open
        case close
        case sub(String, subID: UInt16, since: UInt64)
        case layout(UInt16)
        case unsub(String)
        case focus(String)
        case pause(String)
        case resume(String, since: UInt64)
        case input(subID: UInt16, clientSeq: UInt64, bytes: Data)
        case lease(String, cols: UInt16?, rows: UInt16?)
        case history(subID: UInt16, beforeLine: Int?, count: Int, epoch: UInt64?)
        case ping
    }

    private let lock = NSLock()
    private var recorded: [Call] = []
    private var continuation: AsyncThrowingStream<KoreWebSocketEvent, Error>.Continuation?

    var calls: [Call] { lock.withLock { recorded } }

    private func record(_ call: Call) { lock.withLock { recorded.append(call) } }

    func emit(_ event: KoreWebSocketEvent) {
        _ = lock.withLock { continuation }?.yield(event)
    }

    /// The server closes the connection.
    func finish() { lock.withLock { continuation }?.finish() }

    func openEvents() async throws -> AsyncThrowingStream<KoreWebSocketEvent, Error> {
        record(.open)
        let (stream, continuation) = AsyncThrowingStream<KoreWebSocketEvent, Error>.makeStream()
        lock.withLock { self.continuation = continuation }
        return stream
    }

    func closeConnection() async {
        record(.close)
        finish()
    }

    func bind(clientID: String, kind: String) async throws { record(.bind(clientID)) }
    func subscribeTerminal(id: String, subID: UInt16, sinceSeq: UInt64) async throws { record(.sub(id, subID: subID, since: sinceSeq)) }
    func subscribeLayoutTree(subID: UInt16) async throws { record(.layout(subID)) }
    func unsubscribeTerminal(id: String) async throws { record(.unsub(id)) }
    func focusTerminal(id: String) async throws { record(.focus(id)) }
    func pauseTerminal(id: String) async throws { record(.pause(id)) }
    func resumeTerminal(id: String, sinceSeq: UInt64) async throws { record(.resume(id, since: sinceSeq)) }
    func sendTerminalInput(subID: UInt16, clientSeq: UInt64, bytes: Data) async throws {
        record(.input(subID: subID, clientSeq: clientSeq, bytes: bytes))
    }
    func takeLease(name: String, cols: UInt16?, rows: UInt16?) async throws { record(.lease(name, cols: cols, rows: rows)) }
    func requestHistory(subID: UInt16, beforeLine: Int?, count: Int, epoch: UInt64?) async throws {
        record(.history(subID: subID, beforeLine: beforeLine, count: count, epoch: epoch))
    }
    func sendPing() async throws { record(.ping) }
}

/// Frames are delivered only when the test calls `fire()`.
@MainActor
final class ManualFrameScheduler: KoreFrameScheduler {
    var onFrame: (() -> Void)?
    private(set) var requests = 0
    private(set) var invalidations = 0
    func requestFrame() { requests += 1 }
    func invalidate() { invalidations += 1 }
    func fire() { onFrame?() }
}

@MainActor
final class KoreTerminalStreamControllerTests: XCTestCase {
    private let identity = KoreClientIdentity(clientID: "macos-test-1")
    private var sockets: [FakeTerminalSocket] = []
    private var scheduler: ManualFrameScheduler!

    private var socket: FakeTerminalSocket { sockets.last! }

    private func makeController() -> KoreTerminalStreamController {
        sockets = []
        scheduler = ManualFrameScheduler()
        return KoreTerminalStreamController(identity: identity, clientKind: "macos", frameScheduler: scheduler,
                                            reconnectDelay: { _ in 0 }, heartbeatInterval: 3600,
                                            layoutRefreshInterval: 3600) { [unowned self] in
            let socket = FakeTerminalSocket()
            self.sockets.append(socket)
            return socket
        }
    }

    // MARK: Helpers

    private func waitUntil(_ what: String, timeout: TimeInterval = 2,
                           file: StaticString = #filePath, line: UInt = #line,
                           _ condition: () -> Bool) async {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() {
            if Date() > deadline { return XCTFail("timed out waiting for \(what)", file: file, line: line) }
            try? await Task.sleep(nanoseconds: 2_000_000)
        }
    }

    /// Lets queued main-actor work run, for checking that nothing was sent.
    private func settle() async {
        for _ in 0..<20 { try? await Task.sleep(nanoseconds: 1_000_000) }
    }

    private func hello(clientID: String, bootID: String? = "boot-1") -> KoreWebSocketEvent {
        var object: [String: Any] = ["version": "2", "host_id": "h", "node_ip": "127.0.0.1", "proto": 2,
                                     "client_id": clientID]
        if let bootID { object["boot_id"] = bootID }
        let data = try! JSONSerialization.data(withJSONObject: object)
        return .hello(try! JSONDecoder().decode(KoreWebSocketHello.self, from: data))
    }

    private func subs(_ socket: FakeTerminalSocket) -> [FakeTerminalSocket.Call] {
        socket.calls.filter { if case .sub = $0 { return true } else { return false } }
    }

    private func layouts(_ socket: FakeTerminalSocket) -> Int {
        socket.calls.filter { if case .layout = $0 { return true } else { return false } }.count
    }

    private func inputs(_ socket: FakeTerminalSocket) -> [UInt64] {
        socket.calls.compactMap { if case let .input(_, seq, _) = $0 { return seq } else { return nil } }
    }

    /// Starts the controller and completes the bound handshake.
    private func connect(_ controller: KoreTerminalStreamController, bootID: String = "boot-1") async {
        controller.start()
        await waitUntil("the socket to open") { sockets.last?.calls.contains(.open) == true }
        socket.emit(hello(clientID: identity.clientID, bootID: bootID))
        await waitUntil("the bound state") { controller.state == .open }
    }

    private func snapshotFrame(subID: UInt16, seq: UInt64, ansi: String, extra: [String: Any] = [:]) -> Data {
        var json: [String: Any] = [
            "size": ["cols": 20, "rows": 4], "cursor": ["x": ansi.count, "y": 0, "visible": true, "style": 0],
            "mode_bits": KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap, "seq": seq,
            "scrollback_lines": 0, "viewport_ansi": ansi,
        ]
        json.merge(extra) { $1 }
        let body = try! JSONSerialization.data(withJSONObject: json)
        var payload = Data("KORESNP1".utf8)
        payload.append(0)
        var crc = Self.crc32(body).bigEndian
        payload.append(Data(bytes: &crc, count: 4))
        payload.append(body)
        return BinaryFrame(type: .termViewport, subID: subID, seq: seq, payload: payload).encode()
    }

    private func dataFrame(subID: UInt16, seq: UInt64, _ text: String) -> Data {
        BinaryFrame(type: .termData, subID: subID, seq: seq, payload: Data(text.utf8)).encode()
    }

    private func eventFrame(subID: UInt16, seq: UInt64, type: String) -> Data {
        BinaryFrame(type: .termEvent, subID: subID, seq: seq,
                    payload: Data(#"{"type":"\#(type)","seq":\#(seq)}"#.utf8)).encode()
    }

    private func firstRow(_ controller: KoreTerminalStreamController, _ id: String) -> String {
        guard let grid = controller.screen(for: id)?.grid else { return "" }
        var text = grid.row(0).filter { $0.width > 0 }.map(\.text).joined()
        while text.hasSuffix(" ") { text.removeLast() }
        return text
    }

    private func subID(_ controller: KoreTerminalStreamController, _ id: String) -> UInt16 {
        controller.panes[id]!.subID
    }

    // MARK: Tests

    func testBindsFirstAndSubscribesOnlyAfterTheBoundHello() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        controller.start()
        await waitUntil("the socket to open") { sockets.last?.calls.contains(.open) == true }
        XCTAssertEqual(Array(socket.calls.prefix(2)), [.bind(identity.clientID), .open],
                       "the identity is requested before the connection starts")

        socket.emit(hello(clientID: "ws_7f3a"))
        await settle()
        XCTAssertTrue(subs(socket).isEmpty, "the daemon's unbound greeting starts nothing")
        XCTAssertEqual(layouts(socket), 0)
        XCTAssertNotEqual(controller.state, .open)

        socket.emit(hello(clientID: identity.clientID))
        await waitUntil("the subscription") { !subs(socket).isEmpty }
        socket.emit(hello(clientID: identity.clientID))
        await settle()
        XCTAssertEqual(subs(socket), [.sub("b1", subID: subID(controller, "b1"), since: 0)], "one sub per connection")
        XCTAssertEqual(layouts(socket), 1)
        XCTAssertEqual(controller.lastBootID, "boot-1")
    }

    func testUnchangedTrackingAndLayoutSendNothing() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1", "b2"])
        await connect(controller)
        await waitUntil("both subscriptions") { subs(socket).count == 2 }
        var published = 0
        let observer = controller.$layoutTree.dropFirst().sink { _ in published += 1 }
        defer { observer.cancel() }

        let tree = #"{"t":"layout_tree","tree":{"revision":3,"root":{"type":"leaf","block_id":"b1"}}}"#
        for _ in 0..<5 { socket.emit(.text(tree)) }
        await waitUntil("the layout tree") { controller.layoutTree != nil }
        let before = socket.calls.count
        controller.setTrackedBlocks(["b1", "b2"])
        controller.setTrackedBlocks(["b1", "b2", "b1"])
        controller.resume(blockID: "b1")
        controller.select(block: nil)
        await settle()
        XCTAssertEqual(published, 1, "an unchanged tree is published once")
        XCTAssertEqual(socket.calls.count, before, "nothing re-subscribes")
        XCTAssertEqual(subs(socket).count, 2)
    }

    func testMultiplePanesAreTrackedAndCleanedUp() async throws {
        let controller = makeController()
        controller.setTrackedBlocks(["a", "b"])
        await connect(controller)
        await waitUntil("both subscriptions") { subs(socket).count == 2 }
        let subA = subID(controller, "a"), subB = subID(controller, "b")
        XCTAssertNotEqual(subA, subB)
        socket.emit(.binary(snapshotFrame(subID: subA, seq: 5, ansi: "left")))
        socket.emit(.binary(snapshotFrame(subID: subB, seq: 9, ansi: "right")))
        await waitUntil("both snapshots") {
            controller.paneStream(for: "a")?.needsFullSnapshot == false
                && controller.paneStream(for: "b")?.needsFullSnapshot == false
        }
        controller.publishFrame()
        if KoreTerminalStreamController.usesEngine {
            XCTAssertEqual(firstRow(controller, "a"), "left")
            XCTAssertEqual(firstRow(controller, "b"), "right")
        }

        controller.select(block: "a")
        controller.setTrackedBlocks(["b"])
        await waitUntil("the unsubscribe") { socket.calls.contains(.unsub("a")) }
        XCTAssertNil(controller.panes["a"])
        XCTAssertNil(controller.paneStream(for: "a"))
        XCTAssertNil(controller.selectedBlock)
        XCTAssertNotNil(controller.panes["b"])

        // Frames still in flight for the closed pane are ignored.
        socket.emit(.binary(dataFrame(subID: subA, seq: 7, "xx")))
        controller.setTrackedBlocks(["b", "a"])
        await waitUntil("a fresh subscription") { subs(socket).count == 3 }
        guard case let .sub("a", _, since) = subs(socket).last else { return XCTFail() }
        XCTAssertEqual(since, 0, "a re-added pane starts from a snapshot")
    }

    func testSessionWokenResubscribesForASnapshot() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 400, ansi: "asleep")))
        socket.emit(.binary(dataFrame(subID: sub, seq: 402, "zz")))
        await waitUntil("the data") { controller.paneStream(for: "b1")?.resumeSinceSeq == 402 }

        socket.emit(.binary(eventFrame(subID: sub, seq: 0, type: "session_woken")))
        await waitUntil("the resubscribe") { subs(socket).count == 2 }
        XCTAssertEqual(subs(socket).last, .sub("b1", subID: sub, since: 0))
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 3, ansi: "awake")))
        socket.emit(.binary(dataFrame(subID: sub, seq: 4, "!")))
        await waitUntil("the new stream") { controller.paneStream(for: "b1")?.resumeSinceSeq == 4 }
        controller.publishFrame()
        if KoreTerminalStreamController.usesEngine { XCTAssertEqual(firstRow(controller, "b1"), "awake!") }
    }

    func testUnfillableGapResubscribesForASnapshot() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "ab")))
        await waitUntil("the resume ack wait to end") { controller.paneStream(for: "b1")?.isAttaching == false }
        socket.emit(.binary(dataFrame(subID: sub, seq: 30, "lost")))
        await waitUntil("the resubscribe") { subs(socket).count == 2 }
        XCTAssertEqual(subs(socket).last, .sub("b1", subID: sub, since: 0))
    }

    func testClientSeqContinuesAcrossPaneRebuildsAndReconnects() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        controller.sendText("a", blockID: "b1")
        controller.sendText("b", blockID: "b1")
        await waitUntil("two inputs") { inputs(socket).count == 2 }

        // The pane closes and opens again (a layout change), then the
        // connection drops: neither restarts the counter.
        controller.setTrackedBlocks([])
        controller.setTrackedBlocks(["b1"])
        await waitUntil("the resubscribe") { subs(socket).count == 2 }
        controller.sendText("c", blockID: "b1")
        await waitUntil("a third input") { inputs(socket).count == 3 }
        XCTAssertEqual(inputs(socket), [1, 2, 3])

        let first = socket
        first.finish()
        await waitUntil("a new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello(clientID: identity.clientID))
        await waitUntil("the resubscribe") { subs(socket).count == 1 }
        controller.sendText("d", blockID: "b1")
        await waitUntil("the next input") { inputs(socket).contains(4) }
        XCTAssertEqual(inputs(socket), [3, 4], "the unacknowledged input is replayed with its own seq")
    }

    func testReconnectResumesAndReplaysPendingInput() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        controller.reportViewportSize(blockID: "b1", cols: 100, rows: 30)
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "ab")))
        socket.emit(.binary(dataFrame(subID: sub, seq: 12, "cd")))
        controller.sendText("x", blockID: "b1")
        controller.sendText("y", blockID: "b1")
        await waitUntil("both inputs") { inputs(socket).count == 2 }
        socket.emit(.text(#"{"t":"term_input_ack","id":"b1","client_seq":1,"ok":true}"#))
        await waitUntil("the ack") { controller.panes["b1"]?.input.pending.count == 1 }

        socket.finish()
        await waitUntil("a new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        XCTAssertEqual(Array(socket.calls.prefix(2)), [.bind(identity.clientID), .open])
        socket.emit(hello(clientID: "ws_9"))
        socket.emit(hello(clientID: identity.clientID))
        await waitUntil("the replay") { !inputs(socket).isEmpty }
        let tail = socket.calls.drop { if case .sub = $0 { return false } else { return true } }
        XCTAssertEqual(Array(tail.prefix(3)), [
            .sub("b1", subID: sub, since: 12),
            .lease("b1", cols: 100, rows: 30),
            .input(subID: sub, clientSeq: 2, bytes: Data("y".utf8)),
        ])
        XCTAssertEqual(controller.connectionsOpened, 2)
    }

    func testDaemonRestartStartsOverAndDropsPendingInput() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller, bootID: "boot-1")
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "ab")))
        controller.sendText("x", blockID: "b1")
        await waitUntil("the input") { inputs(socket).count == 1 }

        socket.finish()
        await waitUntil("a new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello(clientID: identity.clientID, bootID: "boot-2"))
        await waitUntil("the subscription") { subs(socket).count == 1 }
        await settle()
        XCTAssertEqual(subs(socket), [.sub("b1", subID: sub, since: 0)])
        XCTAssertTrue(inputs(socket).isEmpty, "input for the old boot is not replayed")
        XCTAssertTrue(controller.panes["b1"]?.input.pending.isEmpty ?? false)
    }

    func testDropBeforeTheBoundHelloStillReconnects() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        socket.finish()
        await waitUntil("the second connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.finish()
        await waitUntil("the third connection") { sockets.count == 3 && socket.calls.contains(.open) }
        socket.emit(hello(clientID: identity.clientID))
        await waitUntil("the subscription") { subs(socket).count == 1 }
        XCTAssertEqual(controller.state, .open)
    }

    func testDataWhileAwaitingTheSnapshotIsHeldThenApplied() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(dataFrame(subID: sub, seq: 12, "cd")))
        await waitUntil("the held frame") { controller.paneStream(for: "b1")?.heldFrameCount == 1 }
        XCTAssertEqual(controller.paneStream(for: "b1")?.resumeSinceSeq, 0)
        controller.publishFrame()
        XCTAssertNil(controller.screen(for: "b1")?.grid)

        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "ab")))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 12 }
        XCTAssertGreaterThan(scheduler.requests, 0, "a frame is requested")
        scheduler.fire()
        XCTAssertEqual(firstRow(controller, "b1"), "abcd")
    }

    func testRestartKeepsPanesWorking() async throws {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "old")))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }

        controller.restart()
        XCTAssertGreaterThan(scheduler.invalidations, 0)
        await waitUntil("the new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello(clientID: identity.clientID))
        await waitUntil("the subscription") { subs(socket).count == 1 }
        XCTAssertEqual(subs(socket), [.sub("b1", subID: sub, since: 0)], "restart takes a full snapshot")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 20, ansi: "new")))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 20 }
        controller.publishFrame()
        if KoreTerminalStreamController.usesEngine { XCTAssertEqual(firstRow(controller, "b1"), "new") }
    }

    func testResumeOnlyForAPausedPane() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "ab")))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        controller.resume(blockID: "b1")
        controller.pause(blockID: "b1")
        controller.pause(blockID: "b1")
        controller.resume(blockID: "b1")
        controller.resume(blockID: "b1")
        await waitUntil("the resume") { socket.calls.contains(.resume("b1", since: 10)) }
        await settle()
        let pauses = socket.calls.filter { $0 == .pause("b1") }.count
        let resumes = socket.calls.filter { $0 == .resume("b1", since: 10) }.count
        XCTAssertEqual([pauses, resumes], [1, 1])
    }

    func testPongOnSubZeroRecordsTheRoundTrip() async {
        let controller = makeController()
        await connect(controller)
        await waitUntil("the heartbeat") { socket.calls.contains(.ping) }
        XCTAssertNil(controller.lastRTTms)
        socket.emit(.binary(BinaryFrame(type: .pingPong, subID: 0, seq: 0, payload: Data()).encode()))
        await waitUntil("the round trip") { controller.lastRTTms != nil }
    }

    func testSelectSendsFocusOnlyOnAChange() async {
        let controller = makeController()
        controller.setTrackedBlocks(["a", "b"])
        await connect(controller)
        await waitUntil("both subscriptions") { subs(socket).count == 2 }
        controller.select(block: "a")
        controller.select(block: "a")
        controller.select(block: "b")
        await waitUntil("the focus") { socket.calls.contains(.focus("b")) }
        await settle()
        XCTAssertEqual(socket.calls.filter { if case .focus = $0 { return true } else { return false } },
                       [.focus("a"), .focus("b")])
    }

    func testStopInvalidatesTheFrameScheduler() async {
        let controller = makeController()
        await connect(controller)
        controller.stop()
        XCTAssertEqual(scheduler.invalidations, 1)
        XCTAssertEqual(controller.state, .idle)
    }

    private func scrollbackFrame(subID: UInt16, _ json: String) -> Data {
        BinaryFrame(type: .termScrollback, subID: subID, seq: 0, payload: Data(json.utf8)).encode()
    }

    private func histories(_ socket: FakeTerminalSocket) -> [FakeTerminalSocket.Call] {
        socket.calls.filter { if case .history = $0 { return true } else { return false } }
    }

    func testGridPublishDoesNotRepublishPanes() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController()
        controller.setTrackedBlocks(["a", "b"])
        await connect(controller)
        await waitUntil("both subscriptions") { subs(socket).count == 2 }
        let subA = subID(controller, "a")
        socket.emit(.binary(snapshotFrame(subID: subA, seq: 10, ansi: "ab")))
        await waitUntil("the snapshot") { controller.paneStream(for: "a")?.resumeSinceSeq == 10 }
        controller.publishFrame()
        let screen = try XCTUnwrap(controller.screen(for: "a"))
        let other = try XCTUnwrap(controller.screen(for: "b"))

        var panePublishes = 0, screenPublishes = 0, otherPublishes = 0
        let observers = [
            controller.$panes.dropFirst().sink { _ in panePublishes += 1 },
            screen.objectWillChange.sink { screenPublishes += 1 },
            other.objectWillChange.sink { otherPublishes += 1 },
        ]
        defer { observers.forEach { $0.cancel() } }
        for i in 0..<5 {
            socket.emit(.binary(dataFrame(subID: subA, seq: 11 + UInt64(i), "x")))
            await waitUntil("frame \(i)") { controller.paneStream(for: "a")?.resumeSinceSeq == 11 + UInt64(i) }
            controller.publishFrame()
        }
        XCTAssertEqual(firstRow(controller, "a"), "abxxxxx")
        XCTAssertEqual(screenPublishes, 5, "each frame publishes the pane's own screen")
        XCTAssertEqual(panePublishes, 0, "output alone never republishes the workspace-level panes")
        XCTAssertEqual(otherPublishes, 0, "nor another pane's screen")

        // A title change is slow state and does reach `panes`.
        socket.emit(.binary(dataFrame(subID: subA, seq: 15 + 7, "\u{1B}]2;hi\u{07}")))
        await waitUntil("the title") { controller.paneStream(for: "a")?.resumeSinceSeq == 22 }
        controller.publishFrame()
        XCTAssertEqual(panePublishes, 1)
        XCTAssertEqual(controller.panes["a"]?.viewport.title, "hi")
    }

    func testHistoryWithEpochsIsKeptAcrossSnapshotsOfTheSameEpoch() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "live",
                                          extra: ["scrollback_lines": 100, "scrollback_base_line": 0, "scrollback_epoch": 1])))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        controller.loadScrollback(blockID: "b1", count: 50)
        await waitUntil("the request") { histories(socket).count == 1 }
        XCTAssertEqual(histories(socket).last, .history(subID: sub, beforeLine: 100, count: 50, epoch: 1))
        let lines = (50..<100).map { "\"h\($0)\"" }.joined(separator: ",")
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":50,"total_lines":100,"base_line":0,"epoch":1,"lines":[\#(lines)]}"#)))
        await waitUntil("the page") { controller.panes["b1"]?.scrollback.linesByIndex.count == 50 }
        XCTAssertEqual(controller.renderState(for: "b1")?.nextHistoryRequestLine, 50)

        // A reconnect snapshot after the daemon wrote 30 lines and trimmed
        // 30: it keeps 30..<130, same epoch.
        socket.emit(.binary(eventFrame(subID: sub, seq: 90, type: "seq_gap")))
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 90, ansi: "live",
                                          extra: ["scrollback_lines": 100, "scrollback_base_line": 30, "scrollback_epoch": 1])))
        await waitUntil("the second snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 90 }
        XCTAssertEqual(controller.panes["b1"]?.scrollback.linesByIndex.count, 50, "the pages are still valid")
        let render = try XCTUnwrap(controller.renderState(for: "b1"))
        XCTAssertEqual(render.historyBaseLine, 30)
        XCTAssertEqual(render.serverFirstLine, 130, "lines 100..<130 are missing between the pages and the screen")
        controller.loadScrollback(blockID: "b1", count: 50)
        await waitUntil("the next request") { histories(socket).count == 2 }
        XCTAssertEqual(histories(socket).last, .history(subID: sub, beforeLine: 130, count: 50, epoch: 1))
        let newer = (100..<130).map { "\"h\($0)\"" }.joined(separator: ",")
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":100,"total_lines":100,"base_line":30,"epoch":1,"lines":[\#(newer)]}"#)))
        await waitUntil("the newer page") { controller.panes["b1"]?.scrollback.linesByIndex.count == 80 }
        XCTAssertEqual(render.serverFirstLine, 50, "the old pages join up again without being reloaded")
        controller.loadScrollback(blockID: "b1", count: 50)
        await waitUntil("the request after that") { histories(socket).count == 3 }
        XCTAssertEqual(histories(socket).last, .history(subID: sub, beforeLine: 50, count: 50, epoch: 1))

        // The daemon answers from a new epoch: everything loaded is dropped.
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":0,"total_lines":80,"base_line":0,"epoch":2,"lines":[]}"#)))
        await waitUntil("the epoch reply") { controller.panes["b1"]?.scrollback.epoch == 2 }
        XCTAssertEqual(render.serverFirstLine, render.historyCutoff, "no page of the old epoch is shown")
        XCTAssertTrue(controller.panes["b1"]?.scrollback.isEmpty ?? false)
        XCTAssertEqual(render.historyEpoch, 2, "the reply's coordinates are adopted")
        XCTAssertEqual(render.nextHistoryRequestLine, 80, "paging restarts at the newest line of epoch 2")
    }

    func testHistoryWithoutEpochsIsDroppedOnEverySnapshot() async throws {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "live", extra: ["scrollback_lines": 100])))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        socket.emit(.binary(scrollbackFrame(subID: sub, #"{"start_line":98,"total_lines":100,"lines":["a","b"]}"#)))
        await waitUntil("the page") { controller.panes["b1"]?.scrollback.linesByIndex.count == 2 }
        socket.emit(.binary(eventFrame(subID: sub, seq: 50, type: "seq_gap")))
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 50, ansi: "live", extra: ["scrollback_lines": 100])))
        await waitUntil("the second snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 50 }
        XCTAssertTrue(controller.panes["b1"]?.scrollback.isEmpty ?? false, "older daemons: line numbers moved")
    }

    func testMouseAndWheelFollowTheProgramsModes() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        let origin = KoreGridPoint(row: 0, col: 0)
        func sent() -> [Data] {
            socket.calls.compactMap { if case let .input(_, 0, bytes) = $0 { return bytes } else { return nil } }
        }
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "")))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        XCTAssertFalse(controller.reportsMouse(blockID: "b1"))
        XCTAssertFalse(controller.sendMouse(blockID: "b1", .press, button: .left, cell: origin))

        // The program turns on 1002 + SGR.
        socket.emit(.binary(dataFrame(subID: sub, seq: 26, "\u{1B}[?1002h\u{1B}[?1006h")))
        await waitUntil("the modes") { controller.reportsMouse(blockID: "b1") }
        XCTAssertTrue(controller.sendMouse(blockID: "b1", .press, button: .left, cell: KoreGridPoint(row: 1, col: 2), buttonsHeld: true))
        controller.wheel(blockID: "b1", lines: 1, cell: origin)
        await waitUntil("two reports") { sent().count == 2 }
        XCTAssertEqual(sent().map { String(decoding: $0, as: UTF8.self) }, ["\u{1B}[<0;3;2M", "\u{1B}[<64;1;1M"])
        XCTAssertTrue(controller.panes["b1"]?.input.pending.isEmpty ?? false, "mouse reports are not retried")

        // Alternate screen without mouse modes: the wheel sends arrows.
        socket.emit(.binary(dataFrame(subID: sub, seq: 26 + 24, "\u{1B}[?1002l\u{1B}[?1006l\u{1B}[?1049h")))
        await waitUntil("the alternate screen") { !controller.reportsMouse(blockID: "b1") }
        controller.wheel(blockID: "b1", lines: -2, cell: origin)
        await waitUntil("the arrows") { sent().count == 3 }
        XCTAssertEqual(sent().last, Data("\u{1B}[B\u{1B}[B".utf8))
        XCTAssertTrue(controller.acceptsWheel(blockID: "b1"))
    }

    private func resizeFrame(subID: UInt16, cols: Int, rows: Int) -> Data {
        BinaryFrame(type: .termResize, subID: subID, seq: 0,
                    payload: Data(#"{"cols":\#(cols),"rows":\#(rows),"pixel_w":0,"pixel_h":0}"#.utf8)).encode()
    }

    func testFirstSnapshotWiderThanTheDefaultKeepsItsHistoryCoordinates() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        // The pane's engine starts at 80 columns; the block is 120 wide.
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "live",
                                          extra: ["size": ["cols": 120, "rows": 4], "scrollback_lines": 100,
                                                  "scrollback_base_line": 0, "scrollback_epoch": 1])))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        XCTAssertEqual(controller.renderState(for: "b1")?.cols, 120)
        XCTAssertEqual(controller.panes["b1"]?.scrollback.epoch, 1, "the snapshot's coordinates are not reset")
        XCTAssertEqual(controller.panes["b1"]?.scrollback.totalLines, 100)
        XCTAssertEqual(controller.renderState(for: "b1")?.historyAvailable, true)
        controller.loadScrollback(blockID: "b1", count: 50)
        await waitUntil("the request") { histories(socket).count == 1 }
        XCTAssertEqual(histories(socket).last, .history(subID: sub, beforeLine: 100, count: 50, epoch: 1))
    }

    func testLiveResizeProbesForTheNewEpochAndPagingResumes() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "live",
                                          extra: ["size": ["cols": 80, "rows": 4], "scrollback_lines": 100,
                                                  "scrollback_base_line": 0, "scrollback_epoch": 1])))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        let lines = (80..<100).map { "\"h\($0)\"" }.joined(separator: ",")
        controller.loadScrollback(blockID: "b1", count: 20)
        await waitUntil("the first page request") { histories(socket).count == 1 }
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":80,"total_lines":100,"base_line":0,"epoch":1,"lines":[\#(lines)]}"#)))
        await waitUntil("the page") { controller.panes["b1"]?.scrollback.linesByIndex.count == 20 }

        // The lease resizes the PTY: the daemon sends TERM_RESIZE, no snapshot.
        socket.emit(.binary(resizeFrame(subID: sub, cols: 120, rows: 4)))
        await waitUntil("the resize") { controller.renderState(for: "b1")?.cols == 120 }
        let render = try XCTUnwrap(controller.renderState(for: "b1"))
        XCTAssertFalse(render.historyAvailable)
        XCTAssertTrue(controller.panes["b1"]?.scrollback.isEmpty ?? false)

        // Scrolling to the top sends one probe without an epoch.
        controller.loadScrollback(blockID: "b1", count: 20)
        controller.loadScrollback(blockID: "b1", count: 20)
        await waitUntil("the probe") { histories(socket).count == 2 }
        await settle()
        XCTAssertEqual(histories(socket).count, 2, "one probe")
        XCTAssertEqual(histories(socket).last, .history(subID: sub, beforeLine: nil, count: 20, epoch: nil))

        // A late page of epoch 1 is ignored; the probe's reply moves to epoch 2.
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":60,"total_lines":100,"base_line":0,"epoch":1,"lines":["stale"]}"#)))
        let newest = (50..<70).map { "\"n\($0)\"" }.joined(separator: ",")
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":50,"total_lines":70,"base_line":0,"epoch":2,"lines":[\#(newest)]}"#)))
        await waitUntil("the new epoch") { render.historyEpoch == 2 }
        XCTAssertTrue(render.historyAvailable)
        XCTAssertEqual(controller.panes["b1"]?.scrollback.epoch, 2)
        XCTAssertEqual(controller.panes["b1"]?.scrollback.linesByIndex[60], "n60", "the stale page was not merged")
        XCTAssertEqual(render.nextHistoryRequestLine, 50)
        controller.loadScrollback(blockID: "b1", count: 20)
        await waitUntil("paging in epoch 2") { histories(socket).count == 3 }
        XCTAssertEqual(histories(socket).last, .history(subID: sub, beforeLine: 50, count: 20, epoch: 2))
    }

    func testLatePageOfAnOlderEpochAfterANewSnapshotIsIgnored() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "live",
                                          extra: ["scrollback_lines": 100, "scrollback_epoch": 1])))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        socket.emit(.binary(eventFrame(subID: sub, seq: 50, type: "seq_gap")))
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 50, ansi: "live",
                                          extra: ["scrollback_lines": 40, "scrollback_epoch": 2])))
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":90,"total_lines":100,"base_line":0,"epoch":1,"lines":["old"]}"#)))
        await waitUntil("the late page") { controller.paneStream(for: "b1")?.resumeSinceSeq == 50 }
        await settle()
        XCTAssertEqual(controller.panes["b1"]?.scrollback.epoch, 2, "the epoch does not go back")
        XCTAssertTrue(controller.panes["b1"]?.scrollback.isEmpty ?? false)
        let render = try XCTUnwrap(controller.renderState(for: "b1"))
        XCTAssertTrue(render.historyAvailable)
        XCTAssertEqual(render.historyEpoch, 2)
        XCTAssertEqual(render.nextHistoryRequestLine, 40)
    }

    func testManualRestartIntoARestartedDaemonDropsPendingInput() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller, bootID: "boot-1")
        await waitUntil("the subscription") { subs(socket).count == 1 }
        controller.sendText("rm -rf build\r", blockID: "b1")
        await waitUntil("the input") { inputs(socket).count == 1 }

        controller.restart()
        await waitUntil("the new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello(clientID: identity.clientID, bootID: "boot-2"))
        await waitUntil("the subscription") { subs(socket).count == 1 }
        await settle()
        XCTAssertTrue(inputs(socket).isEmpty, "keystrokes for the old daemon are not replayed into the new one")
        XCTAssertTrue(controller.panes["b1"]?.input.pending.isEmpty ?? false)
        XCTAssertEqual(controller.lastBootID, "boot-2")
    }

    func testManualRestartIntoTheSameDaemonReplaysPendingInput() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller, bootID: "boot-1")
        await waitUntil("the subscription") { subs(socket).count == 1 }
        controller.sendText("x", blockID: "b1")
        await waitUntil("the input") { inputs(socket).count == 1 }
        controller.restart()
        XCTAssertEqual(controller.lastBootID, "boot-1", "restart keeps the boot ID")
        await waitUntil("the new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello(clientID: identity.clientID, bootID: "boot-1"))
        await waitUntil("the replay") { inputs(socket) == [1] }
    }

    func testAHelloWithoutBootIDAfterAKnownOneIsARestart() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller, bootID: "boot-1")
        await waitUntil("the subscription") { subs(socket).count == 1 }
        controller.sendText("x", blockID: "b1")
        await waitUntil("the input") { inputs(socket).count == 1 }
        socket.finish()
        await waitUntil("the new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello(clientID: identity.clientID, bootID: nil))
        await waitUntil("the subscription") { subs(socket).count == 1 }
        await settle()
        XCTAssertTrue(inputs(socket).isEmpty)
        XCTAssertTrue(controller.panes["b1"]?.input.pending.isEmpty ?? false)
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
