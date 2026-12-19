import XCTest
import Combine
@testable import KoreProtocol
@testable import KoreTerminalCore

/// Regression tests from the final PR #8 review probes: each test replays a
/// failure scenario from the reviews and pins the fixed behaviour.
@MainActor
final class KoreTerminalStreamRegressionTests: XCTestCase {
    private let identity = KoreClientIdentity(clientID: "macos-probe-1")
    private var sockets: [FakeTerminalSocket] = []
    private var scheduler: ManualFrameScheduler!
    private var socket: FakeTerminalSocket { sockets.last! }

    private func makeController(identity: KoreClientIdentity? = nil,
                                resumeDeltaTimeout: TimeInterval = 3600,
                                clientSeqs: KoreClientSeqLedger = KoreClientSeqLedger(),
                                layout: FakeLayoutSource? = nil) -> KoreTerminalStreamController {
        sockets = []
        scheduler = ManualFrameScheduler()
        return KoreTerminalStreamController(identity: identity ?? self.identity, clientKind: "macos", frameScheduler: scheduler,
                                            reconnectDelay: { _ in 0 }, heartbeatInterval: 3600,
                                            layoutRefreshInterval: 3600,
                                            resumeDeltaTimeout: resumeDeltaTimeout,
                                            clientSeqs: clientSeqs, layoutFetcher: layout?.fetcher) { [unowned self] in
            let s = FakeTerminalSocket()
            self.sockets.append(s)
            return s
        }
    }

    private func waitUntil(_ what: String, timeout: TimeInterval = 2, file: StaticString = #filePath, line: UInt = #line,
                           _ condition: () -> Bool) async {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() {
            if Date() > deadline { return XCTFail("timed out waiting for \(what)", file: file, line: line) }
            try? await Task.sleep(nanoseconds: 2_000_000)
        }
    }

    private func settle() async { for _ in 0..<30 { try? await Task.sleep(nanoseconds: 1_000_000) } }

    /// The welcome for the current connection: a resumed replay when its
    /// hello carried a reconnect token, a new client otherwise.
    private func hello(_ clientID: String, boot: String = "boot-1") -> KoreWebSocketEvent {
        guard let last = socket.hello, last.reconnectToken != nil else { return welcomeEvent(bootID: boot) }
        return welcomeEvent(bootID: boot, resumed: true, replayed: true, nextSeq: (last.lastSeq ?? 0) + 1)
    }

    private func subs(_ s: FakeTerminalSocket) -> [FakeTerminalSocket.Call] {
        s.calls.filter { if case .sub = $0 { return true } else { return false } }
    }

    private func inputs(_ s: FakeTerminalSocket) -> [UInt64] {
        s.calls.compactMap { if case let .input(_, seq, _) = $0 { return seq } else { return nil } }
    }

    private func rawInputs(_ s: FakeTerminalSocket) -> [String] {
        s.calls.compactMap { if case let .input(_, 0, b) = $0 { return String(decoding: b, as: UTF8.self) } else { return nil } }
    }

    private func connect(_ c: KoreTerminalStreamController) async {
        c.start()
        await waitUntil("open") { sockets.last?.calls.contains(.open) == true }
        socket.emit(hello(identity.clientID))
        await waitUntil("bound") { c.state == .open }
    }

    private static func crc32(_ data: Data) -> UInt32 {
        var crc: UInt32 = 0xFFFF_FFFF
        for byte in data {
            crc ^= UInt32(byte)
            for _ in 0..<8 { crc = (crc >> 1) ^ (0xEDB8_8320 & (0 &- (crc & 1))) }
        }
        return ~crc
    }

    private func snap(_ sub: UInt16, seq: UInt64, _ ansi: String, extra: [String: Any] = [:]) -> Data {
        var json: [String: Any] = [
            "size": ["cols": 20, "rows": 4], "cursor": ["x": ansi.count, "y": 0, "visible": true, "style": 0],
            "mode_bits": KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap, "seq": seq,
            "scrollback_lines": 0, "viewport_ansi": ansi,
        ]
        json.merge(extra) { $1 }
        let body = try! JSONSerialization.data(withJSONObject: json)
        var payload = Data("KORESNP1".utf8); payload.append(0)
        var crc = Self.crc32(body).bigEndian
        payload.append(Data(bytes: &crc, count: 4)); payload.append(body)
        return BinaryFrame(type: .termViewport, subID: sub, seq: seq, payload: payload).encode()
    }

    private func data(_ sub: UInt16, seq: UInt64, _ text: String) -> Data {
        BinaryFrame(type: .termData, subID: sub, seq: seq, payload: Data(text.utf8)).encode()
    }

    private func ack(_ sub: UInt16, seq: UInt64, delta: Int?) -> Data {
        let d = delta.map { #","delta_bytes":\#($0)"# } ?? ""
        return BinaryFrame(type: .termResumeAck, subID: sub, seq: seq,
                           payload: Data(#"{"resumed":true,"cols":20,"rows":4\#(d)}"#.utf8)).encode()
    }

    private func event(_ sub: UInt16, seq: UInt64, _ type: String) -> Data {
        BinaryFrame(type: .termEvent, subID: sub, seq: seq, payload: Data(#"{"type":"\#(type)","seq":\#(seq)}"#.utf8)).encode()
    }

    private func row0(_ c: KoreTerminalStreamController, _ id: String) -> String {
        guard let g = c.screen(for: id)?.grid else { return "" }
        var t = g.row(0).filter { $0.width > 0 }.map(\.text).joined()
        while t.hasSuffix(" ") { t.removeLast() }
        return t
    }

    private func setUpPane(_ c: KoreTerminalStreamController, _ id: String = "b1") async -> UInt16 {
        c.setTrackedBlocks([id])
        await connect(c)
        await waitUntil("sub") { subs(socket).count == 1 }
        return c.panes[id]!.subID
    }

    // MARK: 1. Overlap repro (Opus): ab@10, cd@12, ack@14 delta 4, cdef@14 must render abcdef

    func testOverlapRepro() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let c = makeController()
        let sub = await setUpPane(c)
        socket.emit(.binary(snap(sub, seq: 10, "ab")))
        socket.emit(.binary(data(sub, seq: 12, "cd")))
        socket.emit(.binary(ack(sub, seq: 14, delta: 4)))
        socket.emit(.binary(data(sub, seq: 14, "cdef")))
        await waitUntil("watermark 14") { c.paneStream(for: "b1")?.resumeSinceSeq == 14 }
        c.publishFrame()
        XCTAssertEqual(row0(c, "b1"), "abcdef")
        XCTAssertEqual(c.paneStream(for: "b1")?.trimmedBytes, 2)
        XCTAssertFalse(c.paneStream(for: "b1")!.needsResync)
    }

    // MARK: 2. Nothing before the welcome on reconnect; resume keeps streams and pending input

    func testNothingBeforeTheWelcomeOnReconnect() async throws {
        let c = makeController()
        let sub = await setUpPane(c)
        socket.emit(.binary(snap(sub, seq: 10, "ab")))
        await waitUntil("snapshot") { c.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        c.sendText("x", blockID: "b1")
        await waitUntil("input") { inputs(socket) == [1] }

        socket.finish()
        await waitUntil("reconnect") { sockets.count == 2 && socket.calls.contains(.open) }
        XCTAssertEqual(socket.calls, [.open], "hello opens the connection")
        // A text frame before the welcome is impossible on M2 (the socket
        // layer refuses it); unrelated control text must not bind anything.
        socket.emit(.text(#"{"t":"pong","ts":1}"#))
        await settle()
        XCTAssertTrue(subs(socket).isEmpty, "nothing starts before the welcome")
        XCTAssertEqual(c.paneStream(for: "b1")?.resumeSinceSeq, 10, "position kept")
        XCTAssertEqual(c.panes["b1"]?.input.pending.count, 1, "pending input kept")
        XCTAssertNotEqual(c.state, .open)

        socket.emit(hello(identity.clientID))
        socket.emit(hello(identity.clientID))
        await waitUntil("resub") { subs(socket).count == 1 }
        await settle()
        XCTAssertEqual(subs(socket), [.sub("b1", subID: sub, since: 10)], "exactly one resume sub")
        XCTAssertEqual(inputs(socket), [1], "pending input replayed with its original client_seq")
    }

    // MARK: 3. Unchanged layout tree / tracking causes no extra subs

    func testUnchangedLayoutNoExtraSubs() async throws {
        let layout = FakeLayoutSource(layoutTree(revision: 7, block: "a"))
        let c = makeController(layout: layout)
        var layoutPublishes = 0
        let o = c.$layoutTree.dropFirst().sink { _ in layoutPublishes += 1 }
        defer { o.cancel() }
        c.setTrackedBlocks(["a", "b"])
        await connect(c)
        await waitUntil("subs") { subs(socket).count == 2 }
        await waitUntil("tree") { c.layoutTree != nil }
        socket.emit(bootstrapResponse(id: socket.requests[0].id, seq: 0))
        for seq in 1...20 { socket.emit(eventText(seq: UInt64(seq))) }
        await waitUntil("refetches") { layout.fetches >= 2 }
        // An older revision arriving late must be ignored.
        layout.tree = layoutTree(revision: 6, block: "b")
        socket.emit(eventText(seq: 21))
        let fetched = layout.fetches
        await waitUntil("the stale fetch") { layout.fetches > fetched }
        await settle()
        let before = socket.calls.count
        for _ in 0..<5 {
            c.setTrackedBlocks(["a", "b"])
            c.setTrackedBlocks(["b", "a"]) // reorder only
            c.resume(blockID: "a")
        }
        await settle()
        XCTAssertEqual(layoutPublishes, 1)
        XCTAssertEqual(c.layoutTree?.revision, 7)
        XCTAssertEqual(socket.calls.count, before, "nothing sent")
        XCTAssertEqual(subs(socket).count, 2)
    }

    // MARK: 4. session_woken: watermark resets, data before the new snapshot is held, resub since 0

    func testSessionWoken() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let c = makeController()
        let sub = await setUpPane(c)
        socket.emit(.binary(snap(sub, seq: 5000, "asleep")))
        await waitUntil("snapshot") { c.paneStream(for: "b1")?.resumeSinceSeq == 5000 }
        socket.emit(.binary(event(sub, seq: 0, "session_woken")))
        await waitUntil("resub") { subs(socket).count == 2 }
        XCTAssertEqual(subs(socket).last, .sub("b1", subID: sub, since: 0))
        // New shell output from seq 0 races the snapshot.
        socket.emit(.binary(data(sub, seq: 6, "$ ")))
        await waitUntil("held") { c.paneStream(for: "b1")?.heldFrameCount == 1 }
        socket.emit(.binary(snap(sub, seq: 4, "new")))
        await waitUntil("applied") { c.paneStream(for: "b1")?.resumeSinceSeq == 6 }
        c.publishFrame()
        XCTAssertEqual(row0(c, "b1"), "new$", "bytes 4..<6 of the 2-byte frame trimmed to 2..: got overlap trim")
    }

    // MARK: 5. client_seq continuity across pane rebuild

    func testClientSeqAcrossRebuild() async throws {
        let c = makeController()
        _ = await setUpPane(c)
        for ch in ["a", "b", "c"] { c.sendText(ch, blockID: "b1") }
        await waitUntil("3 inputs") { inputs(socket).count == 3 }
        c.setTrackedBlocks(["other"])
        c.setTrackedBlocks(["b1"])
        await waitUntil("resub") { subs(socket).filter { if case .sub("b1", _, _) = $0 { return true }; return false }.count == 2 }
        c.sendText("d", blockID: "b1")
        await waitUntil("4th") { inputs(socket).contains(4) }
        XCTAssertFalse(inputs(socket).dropFirst(3).contains(1), "no reuse of client_seq 1 after rebuild")
    }

    /// The app (WorkspaceModel.connect/startTerminalStream) creates a new
    /// controller on every connect, with the per-process identity. The
    /// counters live in the shared ledger, so they keep counting.
    func testNewControllerWithTheSameIdentityKeepsCounting() async throws {
        let shared = KoreClientIdentity(clientID: "macos-shared-1")
        let ledger = KoreClientSeqLedger()
        let c1 = makeController(identity: shared, clientSeqs: ledger)
        c1.setTrackedBlocks(["b1"])
        c1.start()
        await waitUntil("open") { sockets.last?.calls.contains(.open) == true }
        socket.emit(hello(shared.clientID))
        await waitUntil("sub1") { subs(socket).count == 1 }
        c1.sendText("a", blockID: "b1"); c1.sendText("b", blockID: "b1")
        await waitUntil("2 inputs") { inputs(socket).count == 2 }
        c1.stop()

        let c2 = makeController(identity: shared, clientSeqs: ledger)
        c2.setTrackedBlocks(["b1"])
        c2.start()
        await waitUntil("open") { sockets.last?.calls.contains(.open) == true }
        XCTAssertEqual(socket.hello?.client.instanceID, shared.clientID, "same dedup key")
        socket.emit(hello(shared.clientID))
        await waitUntil("sub") { subs(socket).count == 1 }
        c2.sendText("z", blockID: "b1")
        await waitUntil("input") { inputs(socket).count == 1 }
        XCTAssertEqual(inputs(socket), [3], "a seq the daemon's dedup window holds is never reused")
    }

    func testProcessIdentityIsStable() {
        XCTAssertEqual(KoreClientIdentity.process(kind: "macos"), KoreClientIdentity.process(kind: "macos"))
        XCTAssertTrue(KoreControl.isValidInstanceID(KoreClientIdentity.process(kind: "macos").clientID))
    }

    // MARK: 6. Data before snapshot and before resume ack

    func testDataBeforeSnapshotAndBeforeResumeAck() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let c = makeController()
        let sub = await setUpPane(c)
        // Live data before the snapshot (some inside it, some after).
        socket.emit(.binary(data(sub, seq: 9, "Z")))
        socket.emit(.binary(data(sub, seq: 12, "cd")))
        await waitUntil("held") { c.paneStream(for: "b1")?.heldFrameCount == 2 }
        XCTAssertEqual(c.paneStream(for: "b1")?.resumeSinceSeq, 0)
        socket.emit(.binary(snap(sub, seq: 10, "ab")))
        await waitUntil("applied") { c.paneStream(for: "b1")?.resumeSinceSeq == 12 }

        // Reconnect: live data overtakes the resume ack and its delta.
        socket.finish()
        await waitUntil("reconnect") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello(identity.clientID))
        await waitUntil("resub") { subs(socket).count == 1 }
        XCTAssertEqual(subs(socket).last, .sub("b1", subID: sub, since: 12))
        socket.emit(.binary(data(sub, seq: 18, "gh")))
        socket.emit(.binary(data(sub, seq: 20, "ij")))
        await waitUntil("held 2") { c.paneStream(for: "b1")?.heldFrameCount == 2 }
        XCTAssertEqual(c.paneStream(for: "b1")?.resumeSinceSeq, 12)
        XCTAssertFalse(c.paneStream(for: "b1")!.needsResync)
        socket.emit(.binary(ack(sub, seq: 16, delta: 4)))
        await settle()
        XCTAssertEqual(c.paneStream(for: "b1")?.resumeSinceSeq, 12, "watermark waits for the delta")
        socket.emit(.binary(data(sub, seq: 16, "efEF")))
        await waitUntil("drained") { c.paneStream(for: "b1")?.resumeSinceSeq == 20 }
        c.publishFrame()
        XCTAssertEqual(row0(c, "b1"), "abcdefEFghij")
        XCTAssertEqual(subs(socket).count, 1, "no resync needed")
    }

    // MARK: 7. Unfillable gap -> resubscribe since_seq 0, then recover

    func testUnfillableGapResubscribesSinceZero() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let c = makeController()
        let sub = await setUpPane(c)
        socket.emit(.binary(snap(sub, seq: 10, "ab")))
        await waitUntil("snap") { c.paneStream(for: "b1")?.isAttaching == false }
        socket.emit(.binary(data(sub, seq: 40, "XX"))) // starts at 38 > 10
        await waitUntil("resub") { subs(socket).count == 2 }
        XCTAssertEqual(subs(socket).last, .sub("b1", subID: sub, since: 0))
        // Further live frames before the new snapshot must not trigger more resubs.
        socket.emit(.binary(data(sub, seq: 44, "YY")))
        socket.emit(.binary(data(sub, seq: 46, "ZZ")))
        await settle()
        XCTAssertEqual(subs(socket).count, 2, "one resync only")
        socket.emit(.binary(snap(sub, seq: 44, "fresh")))
        await waitUntil("recovered") { c.paneStream(for: "b1")?.resumeSinceSeq == 46 }
        c.publishFrame()
        XCTAssertEqual(row0(c, "b1"), "freshZZ")
    }

    // MARK: 8. Mouse modes 1000/1002/1003/1006 and alt-screen wheel arrows

    func testMouseModes() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let c = makeController()
        let sub = await setUpPane(c)
        var seq: UInt64 = 10
        socket.emit(.binary(snap(sub, seq: seq, "")))
        await waitUntil("snap") { c.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        func feed(_ s: String) async {
            seq += UInt64(s.utf8.count)
            socket.emit(.binary(data(sub, seq: seq, s)))
            let target = seq
            await waitUntil("feed") { c.paneStream(for: "b1")?.resumeSinceSeq == target }
        }
        let p = KoreGridPoint(row: 1, col: 2), q = KoreGridPoint(row: 2, col: 5)

        // 1000 + SGR: press/release reported, motion and drag not.
        await feed("\u{1B}[?1000h\u{1B}[?1006h")
        XCTAssertTrue(c.sendMouse(blockID: "b1", .press, button: .left, cell: p, buttonsHeld: true))
        XCTAssertFalse(c.sendMouse(blockID: "b1", .motion, button: .left, cell: q, buttonsHeld: true), "1000: no drag")
        XCTAssertFalse(c.sendMouse(blockID: "b1", .motion, button: nil, cell: q), "1000: no motion")
        XCTAssertTrue(c.sendMouse(blockID: "b1", .release, button: .left, cell: q))
        // 1002: drag yes, bare motion no.
        await feed("\u{1B}[?1000l\u{1B}[?1002h")
        XCTAssertTrue(c.sendMouse(blockID: "b1", .motion, button: .left, cell: p, buttonsHeld: true), "1002: drag")
        XCTAssertFalse(c.sendMouse(blockID: "b1", .motion, button: nil, cell: q), "1002: no bare motion")
        // 1003: bare motion yes.
        await feed("\u{1B}[?1002l\u{1B}[?1003h")
        XCTAssertTrue(c.sendMouse(blockID: "b1", .motion, button: nil, cell: q), "1003: motion")
        // 1006 off -> X10 encoding.
        await feed("\u{1B}[?1006l")
        XCTAssertTrue(c.sendMouse(blockID: "b1", .press, button: .left, cell: .init(row: 0, col: 0), buttonsHeld: true))
        await waitUntil("5 reports") { rawInputs(socket).count == 5 }
        print("PROBE mouse reports:", rawInputs(socket).map { $0.debugDescription })
        XCTAssertEqual(rawInputs(socket),
                       ["\u{1B}[<0;3;2M", "\u{1B}[<0;6;3m", "\u{1B}[<32;3;2M", "\u{1B}[<35;6;3M", "\u{1B}[M !!"])

        // Mouse reporting off, alt screen: wheel -> arrows (DECCKM honoured).
        await feed("\u{1B}[?1003l\u{1B}[?1049h\u{1B}[?1h")
        XCTAssertFalse(c.reportsMouse(blockID: "b1"))
        c.wheel(blockID: "b1", lines: 3, cell: p)
        await waitUntil("arrows") { rawInputs(socket).count == 6 }
        XCTAssertEqual(rawInputs(socket).last, "\u{1B}OA\u{1B}OA\u{1B}OA")
        // Primary screen, no mouse mode: wheel scrolls the view, sends nothing.
        await feed("\u{1B}[?1049l\u{1B}[?1l")
        let n = socket.calls.count
        c.wheel(blockID: "b1", lines: 2, cell: p)
        await settle()
        XCTAssertEqual(socket.calls.count, n)
    }

    // MARK: 9. A grid publish does not fire workspace-level publishers

    func testGridPublishLeavesWorkspacePublishersAlone() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let c = makeController()
        let sub = await setUpPane(c)
        socket.emit(.binary(snap(sub, seq: 10, "ab")))
        await waitUntil("snap") { c.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        scheduler.fire()
        var controllerChanges = 0, panes = 0, tree = 0, state = 0
        let obs: [AnyCancellable] = [
            c.objectWillChange.sink { controllerChanges += 1 },
            c.$panes.dropFirst().sink { _ in panes += 1 },
            c.$layoutTree.dropFirst().sink { _ in tree += 1 },
            c.$state.dropFirst().sink { _ in state += 1 },
        ]
        defer { obs.forEach { $0.cancel() } }
        for i in 0..<50 {
            socket.emit(.binary(data(sub, seq: 11 + UInt64(i), "x")))
        }
        await waitUntil("all data") { c.paneStream(for: "b1")?.resumeSinceSeq == 60 }
        scheduler.fire()
        XCTAssertEqual([controllerChanges, panes, tree, state], [0, 0, 0, 0])
        XCTAssertEqual(scheduler.requests, 2, "one frame request per burst")
    }

    // MARK: 10. Scrollback epoch-mismatch reply

    func testEpochMismatchReply() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let c = makeController()
        let sub = await setUpPane(c)
        socket.emit(.binary(snap(sub, seq: 10, "live", extra: ["scrollback_lines": 50, "scrollback_base_line": 20, "scrollback_epoch": 3])))
        await waitUntil("snap") { c.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        func histories() -> [FakeTerminalSocket.Call] { socket.calls.filter { if case .history = $0 { return true }; return false } }
        c.loadScrollback(blockID: "b1", count: 10)
        await waitUntil("req") { histories().count == 1 }
        XCTAssertEqual(histories().last, .history(subID: sub, beforeLine: 70, count: 10, epoch: 3))
        // Daemon moved on meanwhile (CSI 3 J, reset, a ring-sized burst):
        // replies with epoch 4 and no lines. Epochs only grow, so the reply
        // is newer, not stale; but its line numbers cannot be lined up with
        // the engine's own rows, so the pane resubscribes for a snapshot of
        // epoch 4 and pages from there (5c91ab4 review).
        socket.emit(.binary(BinaryFrame(type: .termScrollback, subID: sub, seq: 0,
            payload: Data(#"{"start_line":0,"total_lines":40,"base_line":0,"epoch":4,"lines":[]}"#.utf8)).encode()))
        await waitUntil("reply") { c.panes["b1"]?.scrollback.epoch == 4 }
        let render = try XCTUnwrap(c.renderState(for: "b1"))
        XCTAssertFalse(render.historyAvailable)
        c.loadScrollback(blockID: "b1", count: 10)
        await settle()
        XCTAssertEqual(histories().count, 1, "no request in a stale epoch")
        await waitUntil("resubscribe") {
            self.socket.calls.filter { if case .sub = $0 { return true }; return false }.count == 2
        }
        socket.emit(.binary(snap(sub, seq: 30, "live", extra: ["scrollback_lines": 40, "scrollback_base_line": 0, "scrollback_epoch": 4])))
        await waitUntil("snap2") { c.paneStream(for: "b1")?.resumeSinceSeq == 30 }
        XCTAssertTrue(render.historyAvailable)
        c.loadScrollback(blockID: "b1", count: 10)
        await waitUntil("req2") { histories().count == 2 }
        XCTAssertEqual(histories().last, .history(subID: sub, beforeLine: 40, count: 10, epoch: 4))
    }

    // MARK: Regression hunt

    /// stop()/restart() invalidates the scheduler but the coalescer keeps
    /// `isFrameRequested`, so no frame is ever requested again.
    func testRestartWithOutstandingFrameRequestStillPublishes() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let c = makeController()
        let sub = await setUpPane(c)
        socket.emit(.binary(snap(sub, seq: 10, "old")))
        await waitUntil("snap") { c.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        XCTAssertEqual(scheduler.requests, 1, "frame requested, not yet delivered")
        c.restart() // user presses reconnect while output is on screen
        await waitUntil("new conn") { sockets.count == 2 && socket.calls.contains(.open) }
        socket.emit(hello(identity.clientID))
        await waitUntil("sub") { subs(socket).count == 1 }
        socket.emit(.binary(snap(sub, seq: 20, "new")))
        await waitUntil("snap2") { c.paneStream(for: "b1")?.resumeSinceSeq == 20 }
        socket.emit(.binary(data(sub, seq: 21, "!")))
        await waitUntil("data") { c.paneStream(for: "b1")?.resumeSinceSeq == 21 }
        XCTAssertGreaterThan(scheduler.requests, 1, "a frame must be requested after restart")
    }

    /// Hold overflow while awaiting a snapshot, followed by an older
    /// snapshot: the dropped bytes are not noticed until the next output.
    func testHoldOverflowBeforeSnapshotThenOlderSnapshot() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.beginAttach()
        for i in 0...KoreTerminalPaneStream.maxHeldFrames {
            stream.receive(try BinaryFrame.decode(data(1, seq: UInt64(101 + i), "x")))
        }
        XCTAssertEqual(stream.heldFrameCount, 0, "overflow clears the hold")
        stream.receive(try BinaryFrame.decode(snap(1, seq: 50, "ab")))
        XCTAssertTrue(stream.needsResync, "bytes 100..<1126 were dropped after a snapshot at 50; must resync")
    }

    /// Overflow during attach (snapshot present) must request a resync
    /// instead of growing.
    func testHoldOverflowDuringAttachBytesCap() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.receive(try BinaryFrame.decode(snap(1, seq: 10, "ab")))
        stream.beginAttach()
        let big = String(repeating: "y", count: 1 << 20)
        var seq: UInt64 = 1_000
        for _ in 0..<9 {
            seq += UInt64(big.utf8.count)
            stream.receive(BinaryFrame(type: .termData, subID: 1, seq: seq, payload: Data(big.utf8)))
        }
        XCTAssertEqual(stream.heldFrameCount, 0)
        XCTAssertTrue(stream.needsResync)
    }

    /// A resume ack with a delta that never arrives (e.g. evicted) keeps
    /// every later frame held until the cap.
    func testLostDeltaHoldsLiveOutputUntilCap() throws {
        let stream = KoreTerminalPaneStream(render: KoreTerminalPaneRenderState())
        stream.receive(try BinaryFrame.decode(snap(1, seq: 10, "ab")))
        stream.beginAttach()
        stream.receive(try BinaryFrame.decode(ack(1, seq: 14, delta: 4)))
        for i in 0..<20 { stream.receive(try BinaryFrame.decode(data(1, seq: 15 + UInt64(i), "z"))) }
        XCTAssertEqual(stream.heldFrameCount, 20)
        XCTAssertFalse(stream.needsResync)
        // The controller's timeout gives up on the delta: held output is
        // dropped and the pane resyncs from a snapshot.
        XCTAssertFalse(stream.abandonResumeDelta(seq: 99), "only the pending delta's seq counts")
        XCTAssertTrue(stream.abandonResumeDelta(seq: 14))
        XCTAssertEqual(stream.heldFrameCount, 0)
        XCTAssertTrue(stream.needsResync)
    }

    /// Selection inside loaded daemon history while the engine prunes
    /// (monotonic epoch): rows must stay inside the document.
    func testSelectionInServerHistorySurvivesEnginePrune() throws {
        let state = KoreTerminalPaneRenderState(cols: 80, rows: 4, scrollback: 1000)
        let json: [String: Any] = [
            "size": ["cols": 80, "rows": 4], "cursor": ["x": 0, "y": 0, "visible": true, "style": 0],
            "mode_bits": KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap, "seq": 1,
            "scrollback_lines": 10, "scrollback_base_line": 0, "scrollback_epoch": 1, "viewport_ansi": "",
        ]
        state.apply(try JSONDecoder().decode(ViewportSnapshot.self, from: JSONSerialization.data(withJSONObject: json)))
        state.updateServerHistory(Dictionary(uniqueKeysWithValues: (0..<10).map { ($0, "srv\($0)") }), baseLine: 0, epoch: 1)
        _ = state.publish()
        state.scroll(by: state.maxScrollOffset)
        _ = state.publish()
        state.beginSelection(at: KoreGridPoint(row: 1, col: 0), granularity: .line)
        XCTAssertEqual(state.selectedText(), "srv1")
        var text = ""
        for i in 1...1500 { text += "\r\nline\(i)" }
        state.feed(Data(text.utf8))
        _ = state.publish()
        if let sel = state.selection {
            XCTAssertGreaterThanOrEqual(min(sel.start.row, sel.end.row) + 0, -10_000)
            let t = state.selectedText()
            XCTAssertTrue(t == nil || t == "srv1" || t == "", "selected text after prune: \(String(describing: t))")
        }
        let doc = state.maxScrollOffset
        XCTAssertGreaterThanOrEqual(state.scrollOffset, 0)
        XCTAssertLessThanOrEqual(state.scrollOffset, doc)
    }

    /// CRLF line count: N lines joined with CRLF -> N seeded lines, cutoff = base + total - N.
    func testSeededLineCount() throws {
        for (ansi, seeded) in [("a", 1), ("a\r\nb", 2), ("a\r\nb\r\nc", 3), ("\r\n", 2), ("\r\n\r\n", 3)] {
            let state = KoreTerminalPaneRenderState()
            let json: [String: Any] = [
                "size": ["cols": 20, "rows": 4], "cursor": ["x": 0, "y": 0, "visible": true, "style": 0],
                "mode_bits": KoreTerminalMode.cursorVisible | KoreTerminalMode.autoWrap, "seq": 1,
                "scrollback_lines": 10, "scrollback_base_line": 5, "scrollback_epoch": 1,
                "viewport_ansi": "v", "scrollback_ansi": ansi,
            ]
            state.apply(try JSONDecoder().decode(ViewportSnapshot.self, from: JSONSerialization.data(withJSONObject: json)))
            XCTAssertEqual(state.historyCutoff, 5 + 10 - seeded, "ansi \(ansi.debugDescription)")
            XCTAssertEqual(state.engine.scrollbackRowCount, seeded, "engine rows for \(ansi.debugDescription)")
        }
    }

    /// A resume ack whose delta never arrives must not hide live output
    /// forever: after the timeout the pane resubscribes for a snapshot.
    func testControllerResyncsWhenResumeDeltaNeverArrives() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine)
        let c = makeController(resumeDeltaTimeout: 0.05)
        let sub = await setUpPane(c)
        socket.emit(.binary(snap(sub, seq: 10, "ab")))
        await waitUntil("snap") { c.paneStream(for: "b1")?.resumeSinceSeq == 10 }
        socket.emit(.binary(ack(sub, seq: 14, delta: 4)))
        // The delta (seq 14) never arrives; live output after it is held.
        for i in 0..<5 { socket.emit(.binary(data(sub, seq: 15 + UInt64(i), "z"))) }
        await waitUntil("resync sub after timeout") { subs(socket).count == 2 }
        XCTAssertEqual(c.paneStream(for: "b1")?.heldFrameCount, 0)
        XCTAssertEqual(c.paneStream(for: "b1")?.resumeSinceSeq, 0, "resync asks for a snapshot")
    }

    /// The token file is opened without following symlinks and checked on
    /// the descriptor: owner, regular file, mode and size.
    func testTokenFileReadRejectsSymlinkAndSharedModes() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("kore-tok-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let good = dir.appendingPathComponent("good").path
        FileManager.default.createFile(atPath: good, contents: Data("tok-123\n".utf8), attributes: [.posixPermissions: 0o600])
        XCTAssertEqual(try KoreAutoConnect.readTokenSync(at: good), "tok-123")
        let link = dir.appendingPathComponent("link").path
        try FileManager.default.createSymbolicLink(atPath: link, withDestinationPath: good)
        XCTAssertThrowsError(try KoreAutoConnect.readTokenSync(at: link)) {
            XCTAssertEqual($0 as? KoreAutoConnect.TokenError, .notRegularFile)
        }
        let shared = dir.appendingPathComponent("shared").path
        FileManager.default.createFile(atPath: shared, contents: Data("t".utf8), attributes: [.posixPermissions: 0o644])
        XCTAssertThrowsError(try KoreAutoConnect.readTokenSync(at: shared)) {
            XCTAssertEqual($0 as? KoreAutoConnect.TokenError, .sharedPermissions)
        }
    }
}
