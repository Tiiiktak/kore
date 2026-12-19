import XCTest
import KoreProtocol
@testable import KoreTerminalCore

@MainActor
final class KoreDisplayFrameClockTests: XCTestCase {
    private func waitUntil(_ what: String, timeout: TimeInterval = 2, _ condition: () -> Bool) async {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() {
            if Date() > deadline { return XCTFail("timed out waiting for \(what)") }
            try? await Task.sleep(nanoseconds: 2_000_000)
        }
    }

    func testRequestsInOneRefreshDeliverOneFrame() async {
        let clock = KoreDisplayFrameClock()
        var frames = 0
        clock.onFrame = { frames += 1 }
        for _ in 0..<100 { clock.requestFrame() }
        await waitUntil("a frame") { frames == 1 }
        try? await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertEqual(frames, 1, "100 requests before a refresh are one frame")
        XCTAssertEqual(clock.framesDelivered, 1)

        clock.requestFrame()
        await waitUntil("the next frame") { frames == 2 }
        try? await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertEqual(frames, 2, "idle without requests")
    }

    func testInvalidateDropsAPendingFrame() async {
        let clock = KoreDisplayFrameClock()
        var frames = 0
        clock.onFrame = { frames += 1 }
        clock.requestFrame()
        clock.invalidate()
        XCTAssertFalse(clock.isLinked)
        try? await Task.sleep(nanoseconds: 150_000_000)
        XCTAssertEqual(frames, 0, "a stopped stream gets no frame")
        clock.requestFrame()
        await waitUntil("a frame after restarting") { frames == 1 }
    }

    func testABurstOfOutputIsOneGridPerFrame() async throws {
        try XCTSkipUnless(KoreTerminalStreamController.usesEngine, "needs the VT engine")
        let clock = KoreDisplayFrameClock()
        let socket = FakeTerminalSocket()
        let controller = KoreTerminalStreamController(identity: KoreClientIdentity(clientID: "macos-clock"),
                                                      clientKind: "macos", frameScheduler: clock,
                                                      heartbeatInterval: 3600, layoutRefreshInterval: 3600) { socket }
        defer { controller.stop() }
        controller.setTrackedBlocks(["b1"])
        controller.start()
        await waitUntil("the socket") { socket.calls.contains(.open) }
        let hello = try JSONDecoder().decode(KoreWebSocketHello.self, from: Data(
            #"{"version":"2","host_id":"h","node_ip":"127.0.0.1","proto":2,"client_id":"macos-clock","boot_id":"b"}"#.utf8))
        socket.emit(.hello(hello))
        await waitUntil("bound") { controller.state == .open }
        let sub = try XCTUnwrap(controller.panes["b1"]?.subID)
        let screen = try XCTUnwrap(controller.screen(for: "b1"))
        var grids: [UInt64] = []
        let observer = screen.$grid.compactMap { $0?.generation }.sink { grids.append($0) }
        defer { observer.cancel() }

        // A snapshot and 300 output frames reach the controller in one go,
        // before the next refresh.
        let body = try JSONSerialization.data(withJSONObject: [
            "size": ["cols": 20, "rows": 4], "cursor": ["x": 0, "y": 0, "visible": true, "style": 0],
            "mode_bits": 0, "seq": 10, "scrollback_lines": 0, "viewport_ansi": "",
        ])
        var payload = Data("KORESNP1".utf8)
        payload.append(0)
        var crc = ~body.reduce(UInt32(0xFFFF_FFFF)) { crc, byte in
            var crc = crc ^ UInt32(byte)
            for _ in 0..<8 { crc = (crc >> 1) ^ (0xEDB8_8320 & (0 &- (crc & 1))) }
            return crc
        }
        crc = crc.bigEndian
        payload.append(Data(bytes: &crc, count: 4))
        payload.append(body)
        socket.emit(.binary(BinaryFrame(type: .termViewport, subID: sub, seq: 10, payload: payload).encode()))
        var seq: UInt64 = 10
        for i in 0..<300 {
            let bytes = Data("\r\(i)".utf8)
            seq += UInt64(bytes.count)
            socket.emit(.binary(BinaryFrame(type: .termData, subID: sub, seq: seq, payload: bytes).encode()))
        }
        await waitUntil("the burst") { controller.paneStream(for: "b1")?.resumeSinceSeq == seq }
        await waitUntil("a grid") { screen.grid != nil }
        try? await Task.sleep(nanoseconds: 100_000_000)
        let row = screen.grid.map { $0.row(0).filter { $0.width > 0 }.map(\.text).joined().trimmingCharacters(in: .whitespaces) }
        XCTAssertEqual(row, "299")
        XCTAssertLessThanOrEqual(grids.count, clock.framesDelivered, "never more than one grid per frame")
        XCTAssertLessThan(grids.count, 10, "300 frames delivered between refreshes become a few grids")
    }
}
