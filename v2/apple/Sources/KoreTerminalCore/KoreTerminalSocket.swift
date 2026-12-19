import Foundation
import KoreProtocol

/// The calls `KoreTerminalStreamController` makes on one WebSocket
/// connection. `KoreWebSocket` conforms; tests substitute a scripted fake.
public protocol KoreTerminalSocket: AnyObject, Sendable {
    /// Starts the connection. The first event is the server's hello.
    func openEvents() async throws -> AsyncThrowingStream<KoreWebSocketEvent, Error>
    /// Closes the connection; the event stream finishes.
    func closeConnection() async
    /// Requests the identity sent right after the server's first hello.
    /// Call before `openEvents()` so nothing can be sent ahead of it.
    func bind(clientID: String, kind: String) async throws
    func subscribeTerminal(id: String, subID: UInt16, sinceSeq: UInt64) async throws
    func subscribeLayoutTree(subID: UInt16) async throws
    func unsubscribeTerminal(id: String) async throws
    func focusTerminal(id: String) async throws
    func pauseTerminal(id: String) async throws
    func resumeTerminal(id: String, sinceSeq: UInt64) async throws
    func sendTerminalInput(subID: UInt16, clientSeq: UInt64, bytes: Data) async throws
    /// `own_block` with action `take`, optionally resizing the PTY.
    func takeLease(name: String, cols: UInt16?, rows: UInt16?) async throws
    /// `epoch` is the scrollback epoch the lines are numbered in, when the
    /// daemon reports one.
    func requestHistory(subID: UInt16, beforeLine: Int?, count: Int, epoch: UInt64?) async throws
    /// Binary `PING`; the daemon echoes it as a `PONG` frame on sub 0.
    func sendPing() async throws
}

extension KoreWebSocket: KoreTerminalSocket {
    public func openEvents() async throws -> AsyncThrowingStream<KoreWebSocketEvent, Error> { try start() }
    public func closeConnection() async { close() }
    public func bind(clientID: String, kind: String) async throws { try await bindIdentity(clientID, kind: kind) }
    public func subscribeTerminal(id: String, subID: UInt16, sinceSeq: UInt64) async throws {
        try await subscribe(id: id, subID: subID, name: id, sinceSeq: sinceSeq, wantScrollback: false)
    }
    public func subscribeLayoutTree(subID: UInt16) async throws { try await subscribeLayout(id: "__layout__", subID: subID) }
    public func unsubscribeTerminal(id: String) async throws { try await unsubscribe(id: id) }
    public func focusTerminal(id: String) async throws { try await focus(id: id) }
    public func pauseTerminal(id: String) async throws { try await pause(id: id) }
    public func resumeTerminal(id: String, sinceSeq: UInt64) async throws { try await resume(id: id, sinceSeq: sinceSeq) }
    public func sendTerminalInput(subID: UInt16, clientSeq: UInt64, bytes: Data) async throws {
        try await sendInput(subID: subID, clientSeq: clientSeq, bytes: bytes)
    }
    public func takeLease(name: String, cols: UInt16?, rows: UInt16?) async throws {
        try await ownBlock(name: name, action: "take", cols: cols, rows: rows)
    }
    public func requestHistory(subID: UInt16, beforeLine: Int?, count: Int, epoch: UInt64?) async throws {
        try await requestScrollback(subID: subID, beforeLine: beforeLine, count: count, epoch: epoch)
    }
    public func sendPing() async throws { try await ping() }
}

/// Delivers `onFrame` once per display refresh after `requestFrame()`.
/// The app uses a display link; tests and headless hosts use
/// `KoreMainQueueFrameScheduler` or call `publishFrame()` themselves.
@MainActor
public protocol KoreFrameScheduler: AnyObject {
    var onFrame: (() -> Void)? { get set }
    func requestFrame()
    func invalidate()
}

/// Delivers frames on the next main-queue turn.
@MainActor
public final class KoreMainQueueFrameScheduler: KoreFrameScheduler {
    public var onFrame: (() -> Void)?
    private var scheduled = false

    public init() {}

    public func requestFrame() {
        guard !scheduled else { return }
        scheduled = true
        DispatchQueue.main.async { [weak self] in
            guard let self, self.scheduled else { return }
            self.scheduled = false
            self.onFrame?()
        }
    }

    public func invalidate() {
        scheduled = false
    }
}
