import Foundation
import KoreProtocol
@testable import KoreTerminalCore

/// A `welcome` as the M2 daemon sends it (`kore-daemon/src/event_bus.rs`
/// `accept_hello`).
func welcomeEvent(bootID: String = "boot-1", resumed: Bool = false, replayed: Bool? = nil,
                  nextSeq: UInt64? = nil, token: String = "tok-1",
                  features: [String] = ["federation", "snapshot.ghostty.v1"]) -> KoreWebSocketEvent {
    .welcome(KoreControlWelcome(apiServerRevision: 1,
                                client: .init(id: "client:test", reconnectToken: token, resumed: resumed,
                                              replayed: resumed ? replayed : nil, nextSeq: nextSeq),
                                hostID: "host", nodeID: "node", bootID: bootID, features: features))
}

/// One `{"t":"event"}` text frame.
func eventText(seq: UInt64, sessionID: String = "session:1", type: String = "session_view_changed",
               payload: String = #"{"revision":1}"#) -> KoreWebSocketEvent {
    .text(#"{"t":"event","seq":\#(seq),"payload":{"type":"session_event","payload":{"session_id":"\#(sessionID)","event":{"type":"\#(type)","payload":\#(payload)}}}}"#)
}

/// A `response` to `session.bootstrap` with `sessions`, attaching the first.
func bootstrapResponse(id: String, seq: UInt64, sessions: [String] = ["session:1"]) -> KoreWebSocketEvent {
    let list = sessions.map { #"{"session_id":"\#($0)","label":"\#($0)"}"# }.joined(separator: ",")
    let selected = sessions.first.map { #"{"session":{"session_id":"\#($0)","label":"\#($0)"},"view":{}}"# } ?? "null"
    return .text(#"{"t":"response","id":"\#(id)","seq":\#(seq),"payload":{"client_id":"client:test","server_status":{},"attach_all":{"sessions":[\#(list)]},"selected_session":\#(selected)}}"#)
}

func layoutTree(revision: UInt64, block: String) -> KoreLayoutTree {
    try! JSONDecoder().decode(KoreLayoutTree.self, from: Data(
        #"{"revision":\#(revision),"root":{"type":"leaf","block_id":"\#(block)"}}"#.utf8))
}

/// Stands in for `GET /api/v2/layout/tree`.
final class FakeLayoutSource: @unchecked Sendable {
    private let lock = NSLock()
    private var _tree: KoreLayoutTree?
    private var _fetches = 0

    init(_ tree: KoreLayoutTree? = nil) { _tree = tree }

    var tree: KoreLayoutTree? {
        get { lock.withLock { _tree } }
        set { lock.withLock { _tree = newValue } }
    }
    var fetches: Int { lock.withLock { _fetches } }

    struct Unavailable: Error {}

    var fetcher: @Sendable () async throws -> KoreLayoutTree {
        { [self] in
            let tree: KoreLayoutTree? = lock.withLock { _fetches += 1; return _tree }
            guard let tree else { throw Unavailable() }
            return tree
        }
    }
}

/// Counts reconnect attempts the controller asks a delay for.
final class ReconnectRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var _attempts: [Int] = []
    var attempts: [Int] { lock.withLock { _attempts } }
    func delay(_ attempt: Int) -> TimeInterval {
        lock.withLock { _attempts.append(attempt) }
        return 0
    }
}
