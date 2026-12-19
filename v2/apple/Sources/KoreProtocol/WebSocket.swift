import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// One WebSocket message in the order received. Text is kept intact, including
/// unknown controls and input acknowledgements. Binary decoding is left to the caller.
public enum KoreWebSocketEvent: Sendable, Equatable {
    case hello(KoreWebSocketHello)
    case text(String)
    case binary(Data)
}

public struct KoreWebSocketHello: Decodable, Sendable, Equatable {
    public let version: String
    public let hostID: String
    public let nodeIP: String
    public let proto: Int
    public let clientID: String
    /// Identity used by the daemon's `(client_id, block_id)` input dedup cache.
    /// Equal to `clientID` for local clients; optional for older server hellos.
    public let dedupClientID: String?
    public let clientKind: String?
    public let bootID: String?
    enum CodingKeys: String, CodingKey {
        case version, hostID = "host_id", nodeIP = "node_ip", proto, clientID = "client_id"
        case dedupClientID = "dedup_client_id", clientKind = "client_kind", bootID = "boot_id"
    }
}

public enum KoreWebSocketError: Error, Equatable {
    case alreadyStarted
    case notStarted
    case closed
    case invalidHello
    case unsupportedProtocol(Int)
    case invalidSubscription
    case invalidClientIdentity
}

/// Thread-safe shutdown handle for an actor-isolated web socket.
///
/// `URLSessionWebSocketTask` is safe to cancel from any queue. This lets the
/// stream model's `deinit` and UI teardown close the transport without
/// main-actor hopping or leaking the reader task.
public final class KoreWebSocketLifecycle: @unchecked Sendable {
    private let lock = NSLock()
    private var task: URLSessionWebSocketTask?

    public init() {}

    func attach(_ task: URLSessionWebSocketTask) {
        lock.lock(); defer { lock.unlock() }
        self.task = task
    }

    public func cancel() {
        lock.lock(); defer { lock.unlock() }
        task?.cancel(with: .normalClosure, reason: nil)
        task = nil
    }
}

// Kept internal so tests can deterministically exercise ordering and failures.
protocol KoreSocketTransport: Sendable {
    func start()
    func send(_ message: URLSessionWebSocketTask.Message) async throws
    func receive() async throws -> URLSessionWebSocketTask.Message
    func cancel()
}

private final class URLSocketTransport: KoreSocketTransport, @unchecked Sendable {
    private let task: URLSessionWebSocketTask
    private let lifecycle: KoreWebSocketLifecycle
    init(session: URLSession, request: URLRequest, lifecycle: KoreWebSocketLifecycle = KoreWebSocketLifecycle()) {
        task = session.webSocketTask(with: request)
        self.lifecycle = lifecycle
        lifecycle.attach(task)
    }
    func start() { task.resume() }
    func send(_ message: URLSessionWebSocketTask.Message) async throws { try await task.send(message) }
    func receive() async throws -> URLSessionWebSocketTask.Message { try await task.receive() }
    func cancel() { lifecycle.cancel() }
}

/// A single-use connection. Call start once, consume its single event stream,
/// and call close when finished. The unbounded stream preserves received order
/// but callers must consume promptly to avoid unbounded memory growth.
/// Reconnection, subscription replay, heartbeat, and input retry are layered on
/// by the client model; a successful send only means the local transport
/// accepted the message.
public actor KoreWebSocket {
    private enum StartState { case idle, pending, started }
    private enum State { case idle, running, closed }
    private var startState: StartState = .idle
    private var state: State = .idle
    private let transport: any KoreSocketTransport
    private let lifecycle: KoreWebSocketLifecycle
    private var reader: Task<Void, Never>?
    private var sendTail: Task<Void, Never>?
    private var continuation: AsyncThrowingStream<KoreWebSocketEvent, Error>.Continuation?
    private let identityLock = NSLock()
    private var _identityRequest: (id: UUID, clientID: String, kind: String)?
    private var _sentIdentityID: UUID?
    private var helloReceived = false

    private func setIdentityRequest(_ request: (id: UUID, clientID: String, kind: String)?) {
        identityLock.lock(); _identityRequest = request; identityLock.unlock()
    }
    private func takePendingIdentityRequest() -> (id: UUID, clientID: String, kind: String)? {
        identityLock.lock(); defer { identityLock.unlock() }
        guard let request = _identityRequest, _sentIdentityID != request.id else { return nil }
        _sentIdentityID = request.id
        return request
    }

    public init(endpoint: KoreEndpoint, session: URLSession = .shared, clientKind: String? = nil,
                lifecycle: KoreWebSocketLifecycle = KoreWebSocketLifecycle()) throws {
        transport = URLSocketTransport(session: session, request: try endpoint.webSocketRequest(), lifecycle: lifecycle)
        self.lifecycle = lifecycle
    }
    init(transport: any KoreSocketTransport, clientKind: String? = nil,
         lifecycle: KoreWebSocketLifecycle = KoreWebSocketLifecycle()) {
        self.transport = transport
        self.lifecycle = lifecycle
    }

    /// Returns immediately after starting transport. The first event is hello.
    /// Terminating the stream by cancellation closes this connection.
    public func start() throws -> AsyncThrowingStream<KoreWebSocketEvent, Error> {
        guard startState == .idle else { throw KoreWebSocketError.alreadyStarted }
        startState = .started
        state = .running
        let stream = AsyncThrowingStream<KoreWebSocketEvent, Error> { continuation in
            self.continuation = continuation
            continuation.onTermination = { @Sendable [weak self] _ in
                Task { await self?.close() }
            }
            transport.start()
            reader = Task { [weak self] in await self?.readLoop() }
        }
        return stream
    }

    /// Closing is idempotent and finishes the event stream normally. In-flight
    /// sends can have an unknown delivery outcome, including when cancelled.
    public func close() {
        guard state != .closed else { return }
        state = .closed
        lifecycle.cancel()
        transport.cancel()
        reader?.cancel()
        reader = nil
        continuation?.finish()
        continuation = nil
    }

    private func fail(_ error: Error) {
        guard state == .running else { return }
        state = .closed
        transport.cancel()
        continuation?.finish(throwing: error)
        continuation = nil
        reader = nil
    }

    private func readLoop() async {
        var needsHello = true
        do {
            while state == .running {
                let message = try await transport.receive()
                guard state == .running else { return }
                if needsHello {
                    guard case .string(let raw) = message,
                          let data = raw.data(using: .utf8),
                          let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                          object["t"] as? String == "hello",
                          let hello = try? JSONDecoder().decode(KoreWebSocketHello.self, from: data)
                    else { throw KoreWebSocketError.invalidHello }
                    guard hello.proto == 2 else { throw KoreWebSocketError.unsupportedProtocol(hello.proto) }
                    helloReceived = true
                    await sendPendingIdentityIfNeeded()
                    continuation?.yield(.hello(hello))
                    needsHello = false
                } else {
                    switch message {
                    case .string(let text):
                        if let data = text.data(using: .utf8),
                           let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                           object["t"] as? String == "hello",
                           let hello = try? JSONDecoder().decode(KoreWebSocketHello.self, from: data) {
                            guard hello.proto == 2 else { throw KoreWebSocketError.unsupportedProtocol(hello.proto) }
                            await sendPendingIdentityIfNeeded()
                            continuation?.yield(.hello(hello))
                        } else {
                            continuation?.yield(.text(text))
                        }
                    case .data(let data): continuation?.yield(.binary(data))
                    @unknown default: throw KoreWebSocketError.invalidHello
                    }
                }
            }
        } catch { fail(error) }
    }

    /// Send the requested identity binding once per request. A later bind
    /// request gets a new token and is sent immediately; the daemon remains
    /// authoritative for whether a connection may change identity.
    private func sendPendingIdentityIfNeeded() async {
        guard let request = takePendingIdentityRequest() else { return }
        try? await sendIdentity(request.clientID, kind: request.kind)
    }

    /// Send one identity binding frame. The daemon binds the first valid hello
    /// per connection and echoes the effective `dedup_client_id` in its reply.
    private func sendIdentity(_ clientID: String, kind: String) async throws {
        let data = try JSONEncoder().encode(IdentityControl(clientID: clientID, clientKind: kind))
        guard let text = String(data: data, encoding: .utf8) else { throw KoreWebSocketError.invalidSubscription }
        try await send(.string(text))
    }

    /// Serialized in actor admission order. Cancellation before a queued send
    /// starts prevents that send. Cancellation after it starts has an unknown outcome.
    private func send(_ message: URLSessionWebSocketTask.Message) async throws {
        guard state == .running else { throw state == .idle ? KoreWebSocketError.notStarted : KoreWebSocketError.closed }
        try Task.checkCancellation()
        let predecessor = sendTail
        let operation = Task { () throws -> Void in
            _ = await predecessor?.value
            try Task.checkCancellation()
            try await self.performSend(message)
        }
        sendTail = Task { _ = try? await operation.value }
        do {
            try await withTaskCancellationHandler(operation: { try await operation.value }, onCancel: { operation.cancel() })
        } catch {
            if !(error is CancellationError) { fail(error) }
            throw error
        }
    }

    private func performSend(_ message: URLSessionWebSocketTask.Message) async throws {
        guard state == .running else { throw KoreWebSocketError.closed }
        try Task.checkCancellation()
        do {
            try await transport.send(message)
        } catch {
            if !(error is CancellationError) { fail(error) }
            throw error
        }
    }

    private func sendControl<T: Encodable>(_ control: T) async throws {
        let data = try JSONEncoder().encode(control)
        guard let text = String(data: data, encoding: .utf8) else { throw KoreWebSocketError.invalidSubscription }
        try await send(.string(text))
    }

    /// Bind an identity before subscribing on servers that advertise `boot_id`.
    /// The binding is sent immediately after the first server hello and before
    /// any subscription or input sent through this connection. A later server
    /// hello confirms the effective dedup identity.
    public func bindIdentity(_ clientID: String, kind: String) async throws {
        let permitted = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._:-")
        guard !clientID.isEmpty, clientID.utf8.count <= 128,
              clientID.unicodeScalars.allSatisfy({ permitted.contains($0) }),
              ["macos", "ios", "web", "cli"].contains(kind) else {
            throw KoreWebSocketError.invalidClientIdentity
        }
        setIdentityRequest((id: UUID(), clientID: clientID, kind: kind))
        // Before the server hello arrives, readLoop sends the binding right
        // after consuming it. Afterwards send it now. Never send a bare hello
        // first: the daemon binds the first hello on a connection, so a probe
        // would pin a temporary ws_* identity and break input dedup.
        if state == .running, helloReceived {
            await sendPendingIdentityIfNeeded()
        }
    }

    /// IDs must be nonempty and subID nonzero. Reusing either replaces the
    /// corresponding server subscription. Success does not confirm attachment.
    public func subscribe(id: String, subID: UInt16, nodeIP: String? = nil, name: String,
                          sinceSeq: UInt64 = 0, wantScrollback: Bool = false) async throws {
        guard !id.isEmpty, subID != 0, !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw KoreWebSocketError.invalidSubscription
        }
        try await sendControl(Subscription(id: id, subID: subID, nodeIP: nodeIP, name: name,
                                           sinceSeq: sinceSeq, wantScrollback: wantScrollback, layout: false))
    }

    /// Subscribe to the authoritative server layout tree. Passing a nonempty
    /// `name` also attaches that terminal block on the same `sub_id`.
    public func subscribeLayout(id: String, subID: UInt16, nodeIP: String? = nil, name: String? = nil,
                                sinceSeq: UInt64 = 0, wantScrollback: Bool = false) async throws {
        guard !id.isEmpty, subID != 0 else { throw KoreWebSocketError.invalidSubscription }
        let trimmed = name?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        try await sendControl(Subscription(
            id: id,
            subID: subID,
            nodeIP: nodeIP,
            name: trimmed.isEmpty ? nil : trimmed,
            sinceSeq: sinceSeq,
            wantScrollback: wantScrollback,
            layout: true
        ))
    }

    public func resume(id: String, sinceSeq: UInt64) async throws {
        guard !id.isEmpty else { throw KoreWebSocketError.invalidSubscription }
        try await sendControl(ResumeControl(id: id, sinceSeq: sinceSeq))
    }

    public func pause(id: String) async throws {
        guard !id.isEmpty else { throw KoreWebSocketError.invalidSubscription }
        try await sendControl(Control(t: "term_pause", id: id))
    }

    /// `before_line` is a monotonic line index within `epoch` when the daemon
    /// reports epochs (PROTOCOL_V2 §2.6). With `epoch`, a daemon whose epoch
    /// moved on answers with no lines and its current epoch.
    public func requestScrollback(subID: UInt16, beforeLine: Int? = nil, count: Int = 200,
                                  epoch: UInt64? = nil) async throws {
        guard subID != 0 else { throw KoreWebSocketError.invalidSubscription }
        let payload = ScrollbackRequest(beforeLine: beforeLine, count: max(1, min(2000, count)), epoch: epoch)
        let data = try JSONEncoder().encode(payload)
        try await send(.data(BinaryFrame(type: .termScrollbackReq, subID: subID, seq: 0, payload: data).encode()))
    }

    public func sendResize(subID: UInt16, cols: UInt16, rows: UInt16, pixelW: UInt16 = 0, pixelH: UInt16 = 0,
                           lease: String = "take") async throws {
        guard subID != 0, cols > 0, rows > 0, ["take", "request", "disown"].contains(lease) else {
            throw KoreWebSocketError.invalidSubscription
        }
        let payload = ResizeRequest(cols: cols, rows: rows, pixelW: pixelW, pixelH: pixelH, lease: lease)
        let data = try JSONEncoder().encode(payload)
        try await send(.data(BinaryFrame(type: .termResize, subID: subID, seq: 0, payload: data).encode()))
    }

    public func ownBlock(nodeIP: String? = nil, name: String, action: String = "take",
                         cols: UInt16? = nil, rows: UInt16? = nil, pixelW: UInt16 = 0, pixelH: UInt16 = 0) async throws {
        guard !name.isEmpty, ["take", "request", "disown"].contains(action) else {
            throw KoreWebSocketError.invalidSubscription
        }
        try await sendControl(OwnBlockRequest(
            nodeIP: nodeIP,
            name: name,
            action: action,
            cols: cols,
            rows: rows,
            pixelW: pixelW,
            pixelH: pixelH
        ))
    }

    public func ping(timestamp: UInt64 = UInt64(Date().timeIntervalSince1970 * 1000)) async throws {
        var bigEndian = timestamp.bigEndian
        let payload = Data(bytes: &bigEndian, count: MemoryLayout<UInt64>.size)
        try await send(.data(BinaryFrame(type: .pingPong, subID: 0, seq: 0, payload: payload).encode()))
    }
    public func unsubscribe(id: String) async throws {
        guard !id.isEmpty else { throw KoreWebSocketError.invalidSubscription }
        try await sendControl(Control(t: "unsub", id: id))
    }
    public func focus(id: String) async throws {
        guard !id.isEmpty else { throw KoreWebSocketError.invalidSubscription }
        try await sendControl(Control(t: "focus", id: id))
    }
    /// `clientSeq` correlates the daemon's `term_input_ack`. Nonzero values are
    /// deduplicated by the daemon per bound `(client_id, block_id)`.
    public func sendInput(subID: UInt16, clientSeq: UInt64, bytes: Data) async throws {
        guard subID != 0 else { throw KoreWebSocketError.invalidSubscription }
        try await send(.data(BinaryFrame(type: .termInput, subID: subID, seq: clientSeq, payload: bytes).encode()))
    }
}

private struct Control: Encodable { let t: String; let id: String }
private struct IdentityControl: Encodable {
    let t = "hello"
    let protocolVersion = 2
    let clientID: String
    let clientKind: String
    enum CodingKeys: String, CodingKey {
        case t, protocolVersion = "protocol_version", clientID = "client_id", clientKind = "client_kind"
    }
}
private struct Subscription: Encodable {
    let t = "sub"
    let id: String
    let subID: UInt16
    let nodeIP: String?
    let name: String?
    let sinceSeq: UInt64
    let wantScrollback: Bool
    let layout: Bool
    enum CodingKeys: String, CodingKey {
        case t, id, subID = "sub_id", nodeIP = "node_ip", name, sinceSeq = "since_seq", wantScrollback = "want_scrollback", layout
    }
}
private struct ResumeControl: Encodable {
    let t = "term_resume"
    let id: String
    let sinceSeq: UInt64
    enum CodingKeys: String, CodingKey { case t, id, sinceSeq = "since_seq" }
}
struct ScrollbackRequest: Encodable {
    let beforeLine: Int?
    let count: Int
    let epoch: UInt64?
    enum CodingKeys: String, CodingKey { case beforeLine = "before_line", count, epoch }
}
private struct ResizeRequest: Encodable {
    let cols: UInt16
    let rows: UInt16
    let pixelW: UInt16
    let pixelH: UInt16
    let lease: String
    enum CodingKeys: String, CodingKey { case cols, rows, pixelW = "pixel_w", pixelH = "pixel_h", lease }
}
private struct OwnBlockRequest: Encodable {
    let t = "own_block"
    let nodeIP: String?
    let name: String
    let action: String
    let cols: UInt16?
    let rows: UInt16?
    let pixelW: UInt16
    let pixelH: UInt16
    enum CodingKeys: String, CodingKey {
        case t, nodeIP = "node_ip", name, action, cols, rows, pixelW = "pixel_w", pixelH = "pixel_h"
    }
}
