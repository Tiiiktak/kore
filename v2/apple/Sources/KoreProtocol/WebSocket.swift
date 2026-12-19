import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// One WebSocket message in the order received. Text is kept intact, including
/// unknown controls, events, responses and input acknowledgements. Binary
/// decoding is left to the caller.
public enum KoreWebSocketEvent: Sendable, Equatable {
    /// The daemon's answer to this connection's `hello`; always first.
    case welcome(KoreControlWelcome)
    case text(String)
    case binary(Data)
}

public enum KoreWebSocketError: Error, Equatable {
    case alreadyStarted
    case notStarted
    case closed
    /// The first server frame was not a `welcome`.
    case invalidWelcome
    /// `welcome.protocol` is not `kore.control.v2`.
    case unsupportedProtocol(String)
    case invalidSubscription
    /// The hello's `instance_id` would make the daemon refuse it.
    case invalidClientIdentity
    /// The daemon closed the connection, for example 1008 `hello timeout`.
    case serverClosed(code: Int, reason: String)
}

extension KoreWebSocketError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case let .serverClosed(code, reason): return reason.isEmpty ? "closed by server (\(code))" : "closed by server (\(code) \(reason))"
        case let .unsupportedProtocol(name): return "unsupported control protocol \(name)"
        case .invalidWelcome: return "the server did not answer hello with welcome"
        case .invalidClientIdentity: return "invalid client instance_id"
        case .invalidSubscription: return "invalid subscription"
        case .alreadyStarted: return "already started"
        case .notStarted: return "not started"
        case .closed: return "connection closed"
        }
    }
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
    func receive() async throws -> URLSessionWebSocketTask.Message {
        do {
            return try await task.receive()
        } catch {
            // Report the daemon's close code (1008 `hello timeout`, `event
            // backlog exceeded`, ...) instead of a bare socket error.
            guard task.closeCode != .invalid else { throw error }
            let reason = task.closeReason.map { String(decoding: $0, as: UTF8.self) } ?? ""
            throw KoreWebSocketError.serverClosed(code: task.closeCode.rawValue, reason: reason)
        }
    }
    func cancel() { lifecycle.cancel() }
}

/// A single-use connection. Call `start(hello:)` once, consume its single
/// event stream, and call close when finished. The unbounded stream
/// preserves received order but callers must consume promptly to avoid
/// unbounded memory growth. Reconnection, resume, subscription replay,
/// heartbeat, and input retry are layered on by the client model; a
/// successful send only means the local transport accepted the message.
public actor KoreWebSocket {
    private enum State { case idle, running, closed }
    private var started = false
    private var state: State = .idle
    private let transport: any KoreSocketTransport
    private let lifecycle: KoreWebSocketLifecycle
    private var reader: Task<Void, Never>?
    private var sendTail: Task<Void, Never>?
    private var continuation: AsyncThrowingStream<KoreWebSocketEvent, Error>.Continuation?

    public init(endpoint: KoreEndpoint, session: URLSession = .shared,
                lifecycle: KoreWebSocketLifecycle = KoreWebSocketLifecycle()) throws {
        transport = URLSocketTransport(session: session, request: try endpoint.webSocketRequest(), lifecycle: lifecycle)
        self.lifecycle = lifecycle
    }
    init(transport: any KoreSocketTransport, lifecycle: KoreWebSocketLifecycle = KoreWebSocketLifecycle()) {
        self.transport = transport
        self.lifecycle = lifecycle
    }

    /// Starts the transport and sends `hello` as the connection's first
    /// frame, ahead of anything sent later. Returns at once; the stream's
    /// first event is the daemon's `welcome`, and a connection whose first
    /// server frame is anything else fails with `invalidWelcome`.
    /// Terminating the stream by cancellation closes this connection.
    public func start(hello: KoreControlHello) throws -> AsyncThrowingStream<KoreWebSocketEvent, Error> {
        guard !started else { throw KoreWebSocketError.alreadyStarted }
        guard KoreControl.isValidInstanceID(hello.client.instanceID) else { throw KoreWebSocketError.invalidClientIdentity }
        let text = try hello.json()
        started = true
        state = .running
        let stream = AsyncThrowingStream<KoreWebSocketEvent, Error> { continuation in
            self.continuation = continuation
            continuation.onTermination = { @Sendable [weak self] _ in
                Task { await self?.close() }
            }
            transport.start()
            // Every later send waits on this one, so hello is always first.
            sendTail = Task { [weak self] in
                do { try await self?.performSend(.string(text)) } catch {}
            }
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
        var needsWelcome = true
        do {
            while state == .running {
                let message = try await transport.receive()
                guard state == .running else { return }
                if needsWelcome {
                    guard case .string(let raw) = message, let welcome = KoreControlWelcome.parse(raw) else {
                        throw KoreWebSocketError.invalidWelcome
                    }
                    guard welcome.protocolName == KoreControl.protocolName else {
                        throw KoreWebSocketError.unsupportedProtocol(welcome.protocolName)
                    }
                    needsWelcome = false
                    continuation?.yield(.welcome(welcome))
                    continue
                }
                switch message {
                case .string(let text): continuation?.yield(.text(text))
                case .data(let data): continuation?.yield(.binary(data))
                @unknown default: break
                }
            }
        } catch { fail(error) }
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

    /// IDs must be nonempty and subID nonzero. Reusing either replaces the
    /// corresponding server subscription. Success does not confirm attachment.
    public func subscribe(id: String, subID: UInt16, nodeIP: String? = nil, name: String,
                          sinceSeq: UInt64 = 0, wantScrollback: Bool = false) async throws {
        guard !id.isEmpty, subID != 0, !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw KoreWebSocketError.invalidSubscription
        }
        try await sendControl(Subscription(id: id, subID: subID, nodeIP: nodeIP, name: name,
                                           sinceSeq: sinceSeq, wantScrollback: wantScrollback))
    }

    /// Sends one control `request`. Its `response` (or an `err` with an
    /// empty id, for a frame the daemon could not read) arrives as text.
    public func request(_ request: KoreControlRequest) async throws {
        guard !request.id.isEmpty, !request.method.isEmpty else { throw KoreWebSocketError.invalidSubscription }
        try await send(.string(try request.json()))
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

    /// Binary `TERM_RESIZE`: this client's size request for a block it
    /// streams. It applies at once when the client owns the block or no
    /// client does (v2.1 "Size and ownership"; ownership itself is
    /// `session.own_block`, which M2 doesn't implement yet).
    public func sendResize(subID: UInt16, cols: UInt16, rows: UInt16, pixelW: UInt16 = 0, pixelH: UInt16 = 0) async throws {
        guard subID != 0, cols > 0, rows > 0 else { throw KoreWebSocketError.invalidSubscription }
        let payload = ResizeRequest(cols: cols, rows: rows, pixelW: pixelW, pixelH: pixelH)
        let data = try JSONEncoder().encode(payload)
        try await send(.data(BinaryFrame(type: .termResize, subID: subID, seq: 0, payload: data).encode()))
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
    /// deduplicated by the daemon per `(InputDedupKey, block_id)`, the key
    /// being the principal plus `hello.client.instance_id`.
    public func sendInput(subID: UInt16, clientSeq: UInt64, bytes: Data) async throws {
        guard subID != 0 else { throw KoreWebSocketError.invalidSubscription }
        try await send(.data(BinaryFrame(type: .termInput, subID: subID, seq: clientSeq, payload: bytes).encode()))
    }
}

private struct Control: Encodable { let t: String; let id: String }
private struct Subscription: Encodable {
    let t = "sub"
    let id: String
    let subID: UInt16
    let nodeIP: String?
    let name: String
    let sinceSeq: UInt64
    let wantScrollback: Bool
    enum CodingKeys: String, CodingKey {
        case t, id, subID = "sub_id", nodeIP = "node_ip", name, sinceSeq = "since_seq", wantScrollback = "want_scrollback"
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
    enum CodingKeys: String, CodingKey { case cols, rows, pixelW = "pixel_w", pixelH = "pixel_h" }
}
