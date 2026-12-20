import XCTest
import KoreProtocol
@testable import KoreTerminalCore

/// One scripted connection: records every call and lets the test push
/// server events.
final class FakeTerminalSocket: KoreTerminalSocket, @unchecked Sendable {
    enum Call: Equatable {
        case open
        case close
        case request(String)
        case sub(String, subID: UInt16, since: UInt64)
        case unsub(String)
        case focus(String)
        case pause(String)
        case resume(String, since: UInt64)
        case input(subID: UInt16, clientSeq: UInt64, bytes: Data)
        case size(subID: UInt16, cols: UInt16, rows: UInt16)
        case history(subID: UInt16, beforeLine: Int?, count: Int, epoch: UInt64?)
        case ping
    }

    private let lock = NSLock()
    private var recorded: [Call] = []
    private var sentHellos: [KoreControlHello] = []
    private var sentRequests: [KoreControlRequest] = []
    private var continuation: AsyncThrowingStream<KoreWebSocketEvent, Error>.Continuation?

    var calls: [Call] { lock.withLock { recorded } }
    /// The `hello` this connection opened with.
    var hello: KoreControlHello? { lock.withLock { sentHellos.first } }
    var requests: [KoreControlRequest] { lock.withLock { sentRequests } }

    private func record(_ call: Call) { lock.withLock { recorded.append(call) } }

    func emit(_ event: KoreWebSocketEvent) {
        _ = lock.withLock { continuation }?.yield(event)
    }

    /// The server closes the connection.
    func finish() { lock.withLock { continuation }?.finish() }

    /// The connection fails, as a server close code does.
    func fail(_ error: Error) { lock.withLock { continuation }?.finish(throwing: error) }

    func openEvents(hello: KoreControlHello) async throws -> AsyncThrowingStream<KoreWebSocketEvent, Error> {
        lock.withLock { sentHellos.append(hello) }
        record(.open)
        let (stream, continuation) = AsyncThrowingStream<KoreWebSocketEvent, Error>.makeStream()
        lock.withLock { self.continuation = continuation }
        return stream
    }

    func closeConnection() async {
        record(.close)
        finish()
    }

    func sendRequest(_ request: KoreControlRequest) async throws {
        lock.withLock { sentRequests.append(request) }
        record(.request(request.method))
    }
    func subscribeTerminal(id: String, subID: UInt16, sinceSeq: UInt64) async throws { record(.sub(id, subID: subID, since: sinceSeq)) }
    func unsubscribeTerminal(id: String) async throws { record(.unsub(id)) }
    func focusTerminal(id: String) async throws { record(.focus(id)) }
    func pauseTerminal(id: String) async throws { record(.pause(id)) }
    func resumeTerminal(id: String, sinceSeq: UInt64) async throws { record(.resume(id, since: sinceSeq)) }
    func sendTerminalInput(subID: UInt16, clientSeq: UInt64, bytes: Data) async throws {
        record(.input(subID: subID, clientSeq: clientSeq, bytes: bytes))
    }
    func requestSize(subID: UInt16, cols: UInt16, rows: UInt16) async throws { record(.size(subID: subID, cols: cols, rows: rows)) }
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

    private func makeController(reflowResyncDelay: TimeInterval = 0.05, layout: FakeLayoutSource? = nil,
                                reconnectDelay: @escaping (Int) -> TimeInterval = { _ in 0 },
                                layoutRefreshInterval: TimeInterval = 3600) -> KoreTerminalStreamController {
        sockets = []
        scheduler = ManualFrameScheduler()
        return KoreTerminalStreamController(identity: identity, clientKind: "macos", frameScheduler: scheduler,
                                            reconnectDelay: reconnectDelay, heartbeatInterval: 3600,
                                            layoutRefreshInterval: layoutRefreshInterval,
                                            reflowResyncDelay: reflowResyncDelay,
                                            layoutFetcher: layout?.fetcher) { [unowned self] in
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

    /// The welcome that resumes the previous connection's client and
    /// replays its events.
    private func resumedWelcome(_ socket: FakeTerminalSocket, bootID: String = "boot-1") -> KoreWebSocketEvent {
        let last = socket.hello?.lastSeq ?? 0
        return welcomeEvent(bootID: bootID, resumed: true, replayed: true, nextSeq: last + 1, token: "tok-\(sockets.count)")
    }

    private func subs(_ socket: FakeTerminalSocket) -> [FakeTerminalSocket.Call] {
        socket.calls.filter { if case .sub = $0 { return true } else { return false } }
    }

    private func bootstraps(_ socket: FakeTerminalSocket) -> [KoreControlRequest] {
        socket.requests.filter { $0.method == "session.bootstrap" }
    }

    private func inputs(_ socket: FakeTerminalSocket) -> [UInt64] {
        socket.calls.compactMap { if case let .input(_, seq, _) = $0 { return seq } else { return nil } }
    }

    /// Starts the controller and completes the handshake.
    private func connect(_ controller: KoreTerminalStreamController, bootID: String = "boot-1") async {
        controller.start()
        await waitUntil("the socket to open") { sockets.last?.calls.contains(.open) == true }
        socket.emit(welcomeEvent(bootID: bootID))
        await waitUntil("the open state") { controller.state == .open }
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

    func testHelloIsSentFirstAndSubscriptionsWaitForTheWelcome() async throws {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        controller.start()
        await waitUntil("the socket to open") { sockets.last?.calls.contains(.open) == true }
        XCTAssertEqual(socket.calls.first, .open, "the connection opens with hello, before anything else")
        let hello = try XCTUnwrap(socket.hello)
        XCTAssertEqual(hello.client.instanceID, identity.clientID)
        XCTAssertEqual(hello.client.kind, "app")
        XCTAssertEqual(hello.client.platform, "macos")
        XCTAssertEqual(hello.apiRevision, 1)
        XCTAssertEqual(hello.apiMinRevision, 1)
        XCTAssertNil(hello.reconnectToken, "a first connection has nothing to resume")
        XCTAssertNil(hello.lastSeq)
        await settle()
        XCTAssertEqual(socket.calls, [.open], "nothing is sent before the welcome")
        XCTAssertNotEqual(controller.state, .open)

        socket.emit(welcomeEvent())
        await waitUntil("the subscription") { !subs(socket).isEmpty }
        socket.emit(welcomeEvent())
        await settle()
        XCTAssertEqual(subs(socket), [.sub("b1", subID: subID(controller, "b1"), since: 0)], "one sub per connection")
        XCTAssertEqual(bootstraps(socket).count, 1, "a new client bootstraps once")
        XCTAssertEqual(controller.lastBootID, "boot-1")
        XCTAssertEqual(controller.control.reconnectToken, "tok-1")
        XCTAssertEqual(controller.control.clientID, "client:test")
    }

    func testUnchangedTrackingAndLayoutSendNothing() async {
        let layout = FakeLayoutSource(layoutTree(revision: 3, block: "b1"))
        let controller = makeController(layout: layout)
        var published = 0
        let observer = controller.$layoutTree.dropFirst().sink { _ in published += 1 }
        defer { observer.cancel() }
        controller.setTrackedBlocks(["b1", "b2"])
        await connect(controller)
        await waitUntil("both subscriptions") { subs(socket).count == 2 }
        await waitUntil("the layout tree") { controller.layoutTree != nil }
        // Layout events refetch the same tree.
        for seq in 1...5 { socket.emit(eventText(seq: UInt64(seq))) }
        socket.emit(bootstrapResponse(id: bootstraps(socket)[0].id, seq: 0))
        await waitUntil("the refetches") { layout.fetches >= 2 }
        await settle()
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
        socket.emit(resumedWelcome(socket))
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
        XCTAssertEqual(socket.hello?.reconnectToken, "tok-1", "the reconnect resumes the client")
        socket.emit(resumedWelcome(socket))
        await waitUntil("the replay") { !inputs(socket).isEmpty }
        let tail = socket.calls.drop { if case .sub = $0 { return false } else { return true } }
        XCTAssertEqual(Array(tail.prefix(3)), [
            .sub("b1", subID: sub, since: 12),
            .size(subID: sub, cols: 100, rows: 30),
            .input(subID: sub, clientSeq: 2, bytes: Data("y".utf8)),
        ])
        XCTAssertEqual(controller.connectionsOpened, 2)
    }

    func testKeysAndPastesFollowTheEngineModes() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "$ ")))
        await waitUntil("the snapshot") { controller.renderState(for: "b1") != nil && controller.panes["b1"]?.started == true }
        func sent() -> [Data] {
            socket.calls.compactMap { if case let .input(_, _, bytes) = $0 { return bytes } else { return nil } }
        }

        XCTAssertTrue(controller.sendKey(blockID: "b1", KoreKeyEvent(key: .c, modifiers: .control, text: "c")))
        XCTAssertTrue(controller.sendKey(blockID: "b1", KoreKeyEvent(key: .arrowUp)))
        XCTAssertFalse(controller.sendKey(blockID: "b1", KoreKeyEvent(key: .shiftLeft, modifiers: .shift)),
                       "a bare modifier sends nothing")
        XCTAssertTrue(controller.sendTextInput(blockID: "b1", "中文"))
        XCTAssertTrue(controller.sendPaste(blockID: "b1", "a\nb"))
        // The program turns on DECCKM and bracketed paste.
        // seq is the stream offset after the frame: 10 + 13 bytes.
        socket.emit(.binary(dataFrame(subID: sub, seq: 23, "\u{1B}[?1h\u{1B}[?2004h")))
        await waitUntil("the modes") { controller.encodeKey(blockID: "b1", KoreKeyEvent(key: .arrowUp)) == Data("\u{1B}OA".utf8) }
        XCTAssertTrue(controller.sendKey(blockID: "b1", KoreKeyEvent(key: .arrowUp)))
        XCTAssertTrue(controller.sendPaste(blockID: "b1", "x\u{1B}[201~y"))
        await waitUntil("every input") { sent().count == 6 }
        XCTAssertEqual(sent(), [
            Data([0x03]), Data("\u{1B}[A".utf8), Data("中文".utf8), Data("a\rb".utf8),
            Data("\u{1B}OA".utf8), Data("\u{1B}[200~x [201~y\u{1B}[201~".utf8),
        ])
        controller.publishFrame()
        XCTAssertEqual(controller.cursorCell(blockID: "b1"), KoreGridPoint(row: 0, col: 2))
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
        socket.emit(welcomeEvent(bootID: "boot-2", resumed: false))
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
        socket.emit(welcomeEvent(resumed: true, replayed: false))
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
        XCTAssertNil(socket.hello?.reconnectToken, "restart starts a new control client")
        socket.emit(welcomeEvent())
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

        // The daemon answers from a new epoch: everything loaded is
        // dropped, and the pane resubscribes for a snapshot in it.
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":0,"total_lines":80,"base_line":0,"epoch":2,"lines":[]}"#)))
        await waitUntil("the epoch reply") { controller.panes["b1"]?.scrollback.epoch == 2 }
        XCTAssertEqual(render.serverFirstLine, render.historyCutoff, "no page of the old epoch is shown")
        XCTAssertTrue(controller.panes["b1"]?.scrollback.isEmpty ?? false)
        XCTAssertFalse(render.historyAvailable)
        XCTAssertNil(render.nextHistoryRequestLine, "no line numbers are guessed in epoch 2")
        await waitUntil("the resubscribe") { subs(socket).count == 2 }
        XCTAssertEqual(subs(socket).last, .sub("b1", subID: sub, since: 0))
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

    private func sizes(_ socket: FakeTerminalSocket) -> [FakeTerminalSocket.Call] {
        socket.calls.filter { if case .size = $0 { return true } else { return false } }
    }

    /// Pages lines `range` of a daemon history and returns the document
    /// rows the pane shows from the top, through the controller.
    private func pageAll(_ controller: KoreTerminalStreamController, sub: UInt16, epoch: UInt64?,
                         lines: (Int) -> String, count: Int = 4) async throws -> [String] {
        let render = try XCTUnwrap(controller.renderState(for: "b1"))
        while let before = render.nextHistoryRequestLine {
            let asked = histories(socket).count
            controller.loadScrollback(blockID: "b1", count: count)
            await waitUntil("a page request") { histories(socket).count == asked + 1 }
            let start = max(render.historyBaseLine, before - count)
            let body = (start..<before).map { "\"\(lines($0))\"" }.joined(separator: ",")
            let total = render.historyCutoff - render.historyBaseLine
            let epochField = epoch.map { #","base_line":\#(render.historyBaseLine),"epoch":\#($0)"# } ?? ""
            socket.emit(.binary(scrollbackFrame(subID: sub,
                #"{"start_line":\#(start),"total_lines":\#(total)\#(epochField),"lines":[\#(body)]}"#)))
            await waitUntil("the page at \(start)") { render.serverFirstLine == start }
        }
        controller.scroll(blockID: "b1", lines: render.maxScrollOffset)
        controller.publishFrame()
        var rows: [String] = []
        while true {
            if let grid = controller.screen(for: "b1")?.grid {
                for row in 0..<grid.rows {
                    var text = grid.row(row).filter { $0.width > 0 }.map(\.text).joined()
                    while text.hasSuffix(" ") { text.removeLast() }
                    rows.append(text)
                }
            }
            guard render.scrollOffset > 0 else { break }
            let step = min(render.scrollOffset, render.rows)
            controller.scroll(blockID: "b1", lines: -step)
            controller.publishFrame()
            if step < render.rows { rows.removeLast(render.rows - step) }
        }
        return rows
    }

    func testABurstOfResizesResubscribesOnce() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController(reflowResyncDelay: 0.15)
        controller.setTrackedBlocks(["b1"])
        controller.reportViewportSize(blockID: "b1", cols: 120, rows: 4)
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "live",
                                          extra: ["size": ["cols": 80, "rows": 4], "scrollback_lines": 100,
                                                  "scrollback_epoch": 1])))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        // A window drag: the size request resizes the PTY several times in a row.
        for cols in [90, 100, 110, 120] {
            socket.emit(.binary(resizeFrame(subID: sub, cols: cols, rows: 4)))
            try? await Task.sleep(nanoseconds: 20_000_000)
        }
        await waitUntil("the last resize") { controller.renderState(for: "b1")?.cols == 120 }
        XCTAssertEqual(subs(socket).count, 1, "nothing while the width keeps changing")
        await waitUntil("the resubscribe") { subs(socket).count == 2 }
        try? await Task.sleep(nanoseconds: 300_000_000)
        XCTAssertEqual(subs(socket).count, 2, "exactly one resubscribe for the burst")
        XCTAssertEqual(subs(socket).last, .sub("b1", subID: sub, since: 0))
        XCTAssertEqual(sizes(socket).last, .size(subID: sub, cols: 120, rows: 4),
                       "the PTY has this view's size, so the size is requested again")
        XCTAssertEqual(controller.panes["b1"]?.scrollback.reflowsSinceSnapshot, 4)
        XCTAssertEqual(controller.panes["b1"]?.scrollback.epochFloor, 5)

        // The new snapshot brings the history back.
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 20, ansi: "live",
                                          extra: ["size": ["cols": 120, "rows": 4], "scrollback_lines": 60,
                                                  "scrollback_epoch": 5])))
        await waitUntil("the new snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 20 }
        XCTAssertEqual(controller.renderState(for: "b1")?.historyAvailable, true)
        XCTAssertEqual(controller.renderState(for: "b1")?.nextHistoryRequestLine, 60)
    }

    func testAResizeByAnotherClientIsNotFoughtOver() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        controller.reportViewportSize(blockID: "b1", cols: 80, rows: 4)
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "live")))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        let sizesBefore = sizes(socket).count
        socket.emit(.binary(resizeFrame(subID: sub, cols: 132, rows: 4)))
        await waitUntil("the resubscribe") { subs(socket).count == 2 }
        await settle()
        XCTAssertEqual(sizes(socket).count, sizesBefore, "the other client's size is left alone")
    }

    func testSoftWrappedHistoryIsContiguousAfterAReflow() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        for epoch in [UInt64?.some(1), nil] {
            let controller = makeController()
            controller.setTrackedBlocks(["b1"])
            await connect(controller)
            await waitUntil("the subscription") { subs(socket).count == 1 }
            let sub = subID(controller, "b1")
            func extra(_ cols: Int, _ lines: Int, _ e: UInt64?) -> [String: Any] {
                var fields: [String: Any] = ["size": ["cols": cols, "rows": 4], "scrollback_lines": lines]
                if let e { fields["scrollback_epoch"] = e }
                return fields
            }
            // At 20 columns each 30-character line takes two rows. The
            // snapshot seeds w0 and w1 as hard breaks on the screen; live
            // output w2...w13 then soft-wraps into the engine's own
            // scrollback, which a reflow would line up wrongly.
            let long = { (n: Int) in "w\(n)-" + String(repeating: "x", count: 30 - "w\(n)-".count) }
            socket.emit(.binary(snapshotFrame(subID: sub, seq: 10,
                                              ansi: "\(long(0).prefix(20))\r\n\(long(0).dropFirst(20))\r\n\(long(1).prefix(20))\r\n\(long(1).dropFirst(20))",
                                              extra: extra(20, 0, epoch))))
            await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
            let output = Data((2...13).map { "\r\n" + long($0) }.joined().utf8)
            socket.emit(.binary(dataFrame(subID: sub, seq: 10 + UInt64(output.count), String(decoding: output, as: UTF8.self))))
            await waitUntil("the output") { (controller.renderState(for: "b1")?.engine.scrollbackRowCount ?? 0) > 20 }

            // The PTY widens to 40: lines unwrap on the daemon, not on the
            // engine's hard-broken rows. The pane resubscribes.
            socket.emit(.binary(resizeFrame(subID: sub, cols: 40, rows: 4)))
            await waitUntil("the resubscribe") { subs(socket).count == 2 }
            // Daemon at 40 columns: w0...w11 in history (one row each),
            // w12, w13 and two blank rows on the screen.
            socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "\(long(12))\r\n\(long(13))",
                                              extra: extra(40, 12, epoch.map { $0 + 1 }))))
            await waitUntil("the reflowed snapshot") { controller.renderState(for: "b1")?.historyAvailable == true }
            let rows = try await pageAll(controller, sub: sub, epoch: epoch.map { $0 + 1 }, lines: long)
            let words = rows.filter { $0.hasPrefix("w") }.map { String($0.prefix { $0 != "-" }) }
            XCTAssertEqual(words, (0...13).map { "w\($0)" },
                           "epoch \(String(describing: epoch)): every line once, in order, nothing missing")
            controller.stop()
        }
    }

    func testMismatchReplyBeforeResizeFrameStillRecovers() async throws {
        // Regression from the 5c91ab4 review: the mismatch reply (epoch 2)
        // arrives before the TERM_RESIZE of the same reflow.
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        controller.reportViewportSize(blockID: "b1", cols: 120, rows: 4)
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "live",
                                          extra: ["size": ["cols": 80, "rows": 4], "scrollback_lines": 500,
                                                  "scrollback_base_line": 0, "scrollback_epoch": 1])))
        await waitUntil("the snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        controller.loadScrollback(blockID: "b1")
        await waitUntil("the request") { histories(socket).count == 1 }
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":0,"total_lines":520,"base_line":0,"epoch":2,"lines":[]}"#)))
        await waitUntil("the mismatch reply") { controller.panes["b1"]?.scrollback.epoch == 2 }
        socket.emit(.binary(resizeFrame(subID: sub, cols: 120, rows: 4))) // the reflow that made epoch 2
        await waitUntil("the resize") { controller.renderState(for: "b1")?.cols == 120 }
        let scrollback = try XCTUnwrap(controller.panes["b1"]?.scrollback)
        XCTAssertEqual(scrollback.epochFloor, 2, "one reflow since the epoch-1 snapshot; the reply's epoch is not a base")
        // A page of epoch 2 is still taken.
        socket.emit(.binary(scrollbackFrame(subID: sub,
            #"{"start_line":518,"total_lines":520,"base_line":0,"epoch":2,"lines":["a","b"]}"#)))
        await waitUntil("the epoch-2 page") { controller.panes["b1"]?.scrollback.linesByIndex.count == 2 }
        // One resubscribe for both signals, then paging in epoch 2.
        await waitUntil("the resubscribe") { subs(socket).count == 2 }
        await settle()
        XCTAssertEqual(subs(socket).count, 2)
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 30, ansi: "live",
                                          extra: ["size": ["cols": 120, "rows": 4], "scrollback_lines": 520,
                                                  "scrollback_base_line": 0, "scrollback_epoch": 2])))
        await waitUntil("the epoch-2 snapshot") { controller.paneStream(for: "b1")?.resumeSinceSeq == 30 }
        let render = try XCTUnwrap(controller.renderState(for: "b1"))
        XCTAssertTrue(render.historyAvailable, "paging recovers in epoch 2")
        XCTAssertEqual(render.historyEpoch, 2)
        XCTAssertEqual(render.serverFirstLine, 518, "the epoch-2 page is kept")
        controller.loadScrollback(blockID: "b1", count: 50)
        await waitUntil("paging") { histories(socket).count == 2 }
        XCTAssertEqual(histories(socket).last, .history(subID: sub, beforeLine: 518, count: 50, epoch: 2))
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
        socket.emit(welcomeEvent(bootID: "boot-2"))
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
        socket.emit(welcomeEvent(bootID: "boot-1"))
        await waitUntil("the replay") { inputs(socket) == [1] }
    }

    // MARK: v2.1 control handshake

    func testReconnectResumesWithTokenAndLastSeqAndSkipsTheBootstrap() async throws {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the bootstrap") { bootstraps(socket).count == 1 }
        socket.emit(bootstrapResponse(id: bootstraps(socket)[0].id, seq: 0, sessions: ["session:1", "session:2"]))
        for seq in 1...3 { socket.emit(eventText(seq: UInt64(seq), type: "client_connected", payload: "{}")) }
        await waitUntil("the sessions and events") { controller.sessions.count == 2 && controller.control.lastSeq == 3 }

        socket.finish()
        await waitUntil("a new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        let hello = try XCTUnwrap(socket.hello)
        XCTAssertEqual(hello.reconnectToken, "tok-1")
        XCTAssertEqual(hello.lastSeq, 3)
        XCTAssertEqual(hello.client.instanceID, identity.clientID)
        socket.emit(welcomeEvent(resumed: true, replayed: true, nextSeq: 4, token: "tok-2"))
        await waitUntil("the resubscribe") { subs(socket).count == 1 }
        socket.emit(eventText(seq: 4, type: "client_connected", payload: "{}"))
        await waitUntil("the replayed event") { controller.control.lastSeq == 4 }
        await settle()
        XCTAssertTrue(bootstraps(socket).isEmpty, "a replay continues the event stream")
        XCTAssertEqual(controller.sessions.count, 2)
        XCTAssertEqual(controller.control.reconnectToken, "tok-2")
    }

    func testReplayedFalseBootstrapsAgainAndKeepsTerminalPositions() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        socket.emit(bootstrapResponse(id: bootstraps(socket)[0].id, seq: 0))
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "ab")))
        controller.sendText("x", blockID: "b1")
        await waitUntil("the input") { inputs(socket) == [1] }
        socket.emit(eventText(seq: 1))
        await waitUntil("the event") { controller.control.lastSeq == 1 }

        socket.finish()
        await waitUntil("a new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        XCTAssertEqual(socket.hello?.lastSeq, 1)
        socket.emit(welcomeEvent(resumed: true, replayed: false, token: "tok-2"))
        await waitUntil("the bootstrap") { bootstraps(socket).count == 1 }
        await waitUntil("the resubscribe") { subs(socket).count == 1 }
        XCTAssertEqual(controller.control.lastSeq, 0, "seq restarts at 1")
        XCTAssertEqual(subs(socket), [.sub("b1", subID: sub, since: 10)], "the same boot: terminals resume")
        await waitUntil("the replay") { inputs(socket) == [1] }
        XCTAssertEqual(socket.calls.firstIndex(of: .request("session.bootstrap")), 1,
                       "the bootstrap is the first request after the welcome")
    }

    func testANewBootIDDropsUnackedInputEvenWhenResumed() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller, bootID: "boot-1")
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        socket.emit(.binary(snapshotFrame(subID: sub, seq: 10, ansi: "ab")))
        controller.sendText("x", blockID: "b1")
        controller.sendText("y", blockID: "b1")
        await waitUntil("the inputs") { inputs(socket) == [1, 2] }
        socket.emit(.text(#"{"t":"term_input_ack","id":"b1","client_seq":2,"ok":false,"error":"in_flight"}"#))
        await settle()

        socket.finish()
        await waitUntil("a new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(welcomeEvent(bootID: "boot-2", resumed: true, replayed: true, nextSeq: 1, token: "tok-2"))
        await waitUntil("the subscription") { subs(socket).count == 1 }
        try? await Task.sleep(for: .milliseconds(300))
        XCTAssertEqual(subs(socket), [.sub("b1", subID: sub, since: 0)], "a new boot takes a full snapshot")
        XCTAssertTrue(inputs(socket).isEmpty, "neither the pending nor the in_flight input is retried")
        XCTAssertEqual(controller.inFlightInputCount(blockID: "b1"), 0)
        XCTAssertEqual(bootstraps(socket).count, 1)
        XCTAssertEqual(controller.lastBootID, "boot-2")
        controller.sendText("z", blockID: "b1")
        await waitUntil("new input") { inputs(socket) == [3] }
    }

    func testAPolicyCloseReconnectsWithBackoff() async {
        let recorder = ReconnectRecorder()
        let controller = makeController(reconnectDelay: recorder.delay)
        controller.setTrackedBlocks(["b1"])
        controller.start()
        for n in 1...3 {
            await waitUntil("connection \(n)") { sockets.count == n && socket.calls.contains(.open) }
            socket.fail(KoreWebSocketError.serverClosed(code: 1008, reason: "hello timeout"))
        }
        await waitUntil("connection 4") { sockets.count == 4 && socket.calls.contains(.open) }
        XCTAssertEqual(recorder.attempts, [0, 1, 2], "each failed handshake backs off further")
        XCTAssertEqual(controller.state, .connecting, "never .failed while the handshake is retried")
        socket.emit(welcomeEvent())
        await waitUntil("open") { controller.state == .open }
        socket.fail(KoreWebSocketError.serverClosed(code: 1008, reason: "event backlog exceeded"))
        await waitUntil("connection 5") { sockets.count == 5 && socket.calls.contains(.open) }
        XCTAssertEqual(recorder.attempts.last, 0, "a welcome resets the backoff")
        XCTAssertEqual(KoreTerminalStreamController.defaultReconnectDelay(0) < KoreTerminalStreamController.defaultReconnectDelay(5), true)
    }

    func testUnknownFramesAndControlErrorsNeverFailTheController() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller)
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let id = bootstraps(socket)[0].id
        socket.emit(.text(#"{"t":"something_new","x":1}"#))
        socket.emit(.text(#"{"t":"layout_tree","tree":{"revision":9}}"#))
        socket.emit(.text(#"{"no_t":true}"#))
        socket.emit(.text("not json"))
        socket.emit(.text(#"{"t":"err","id":"","error":"message \"own_block\" was removed in v2.1","code":"bad_request"}"#))
        socket.emit(.text(#"{"t":"event","seq":1,"payload":{"type":"brand_new_event","payload":{"x":1}}}"#))
        socket.emit(.text(#"{"t":"response","id":"\#(id)","seq":1,"error":{"code":"internal","message":"boom","status":500}}"#))
        socket.emit(.text(#"{"t":"response","id":"unrelated","seq":1,"payload":{}}"#))
        await waitUntil("the bootstrap failure") { controller.lastControlError?.contains("boom") == true }
        await settle()
        XCTAssertEqual(controller.state, .open)
        XCTAssertEqual(sockets.count, 1, "no reconnect")
        XCTAssertEqual(controller.control.lastSeq, 1, "an unknown event type still counts")
        XCTAssertNil(controller.layoutTree, "the removed layout_tree message is ignored")
        XCTAssertNil(controller.panes["b1"]?.lastError)
        // The terminal keeps working.
        controller.sendText("x", blockID: "b1")
        await waitUntil("input") { inputs(socket) == [1] }
    }

    func testAnEventGapReconnectsWithoutLastSeq() async throws {
        let controller = makeController()
        await connect(controller)
        await waitUntil("the bootstrap") { bootstraps(socket).count == 1 }
        socket.emit(bootstrapResponse(id: bootstraps(socket)[0].id, seq: 0))
        socket.emit(eventText(seq: 1))
        socket.emit(eventText(seq: 3))
        await waitUntil("a new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        let hello = try XCTUnwrap(socket.hello)
        XCTAssertEqual(hello.reconnectToken, "tok-1")
        XCTAssertNil(hello.lastSeq, "the stream starts over")
        socket.emit(welcomeEvent(resumed: true, replayed: false, token: "tok-2"))
        await waitUntil("the bootstrap") { bootstraps(socket).count == 1 }
    }

    func testLayoutComesFromTheFetcherAndFollowsEvents() async {
        let layout = FakeLayoutSource(layoutTree(revision: 1, block: "b1"))
        let controller = makeController(layout: layout)
        await connect(controller)
        await waitUntil("the first tree") { controller.layoutTree?.revision == 1 }
        socket.emit(bootstrapResponse(id: bootstraps(socket)[0].id, seq: 0))
        await waitUntil("the post-bootstrap read") { layout.fetches >= 2 }
        let afterBootstrap = layout.fetches

        // A client event does not touch the layout.
        socket.emit(eventText(seq: 1, type: "client_connected", payload: "{}"))
        await settle()
        XCTAssertEqual(layout.fetches, afterBootstrap)

        layout.tree = layoutTree(revision: 2, block: "b2")
        socket.emit(eventText(seq: 2, type: "block_created", payload: #"{"block_id":"b2"}"#))
        await waitUntil("the new tree") { controller.layoutTree?.revision == 2 }

        // A failed read keeps the tree and the connection.
        layout.tree = nil
        socket.emit(eventText(seq: 3, type: "block_closed", payload: #"{"block_id":"b2"}"#))
        await waitUntil("the failed read") { layout.fetches > afterBootstrap + 1 }
        await settle()
        XCTAssertEqual(controller.layoutTree?.revision, 2)
        XCTAssertEqual(controller.state, .open)
    }

    func testReleaseViewportSizeDoesNotResendHiddenPaneSizeOnReconnect() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1", "b2"])
        await connect(controller, bootID: "boot-1")
        await waitUntil("both subscriptions") { subs(socket).count == 2 }
        let sub1 = subID(controller, "b1"), sub2 = subID(controller, "b2")

        controller.reportViewportSize(blockID: "b1", cols: 52, rows: 47)
        controller.reportViewportSize(blockID: "b2", cols: 52, rows: 47)
        await waitUntil("both sizes") {
            sizes(socket).contains(.size(subID: sub1, cols: 52, rows: 47))
                && sizes(socket).contains(.size(subID: sub2, cols: 52, rows: 47))
        }

        // b2 goes off-screen; its desired size is released.
        controller.releaseViewportSize(blockID: "b2")

        // Reconnect: b1 asks for its visible size again, b2 does not.
        socket.finish()
        await waitUntil("a new connection") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(welcomeEvent(bootID: "boot-2", resumed: false))
        await waitUntil("both subscriptions again") { subs(socket).count == 2 }
        await waitUntil("b1's size") { sizes(socket).contains(.size(subID: subID(controller, "b1"), cols: 52, rows: 47)) }
        await settle()
        XCTAssertFalse(sizes(socket).contains(.size(subID: subID(controller, "b2"), cols: 52, rows: 47)),
                       "a hidden pane does not re-send its previous size on reconnect")

        // Visible again at the same size: the report is sent at once.
        controller.reportViewportSize(blockID: "b2", cols: 52, rows: 47)
        await waitUntil("b2's size") { sizes(socket).contains(.size(subID: subID(controller, "b2"), cols: 52, rows: 47)) }
    }

    func testReportViewportSizeForceResendsIdenticalSize() async {
        let controller = makeController()
        controller.setTrackedBlocks(["b1"])
        await connect(controller, bootID: "boot-1")
        await waitUntil("the subscription") { subs(socket).count == 1 }
        let sub = subID(controller, "b1")
        let wanted = FakeTerminalSocket.Call.size(subID: sub, cols: 52, rows: 47)

        controller.reportViewportSize(blockID: "b1", cols: 52, rows: 47)
        await waitUntil("the first size") { sizes(socket).filter { $0 == wanted }.count == 1 }

        // An identical report is skipped.
        controller.reportViewportSize(blockID: "b1", cols: 52, rows: 47)
        await settle()
        XCTAssertEqual(sizes(socket).filter { $0 == wanted }.count, 1)

        // A forced report is sent even though the size matches.
        controller.reportViewportSize(blockID: "b1", cols: 52, rows: 47, force: true)
        await waitUntil("the forced size") { sizes(socket).filter { $0 == wanted }.count == 2 }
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
