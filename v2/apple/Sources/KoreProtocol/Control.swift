import Foundation

/// Constants of the v2.1 control protocol on `/ws` (PROTOCOL_V2.md "Control
/// protocol and event stream", `kore_proto::object_model`).
public enum KoreControl {
    /// `welcome.protocol` a client accepts.
    public static let protocolName = "kore.control.v2"
    /// Kore's own API revision namespace (`KORE_API_REVISION`).
    public static let apiRevision: UInt32 = 1
    public static let apiMinRevision: UInt32 = 1
    /// `features` value for GHOSTSNP snapshots (PROTOCOL_V2.md §2.5).
    public static let featureSnapshotGhosttyV1 = "snapshot.ghostty.v1"
    /// Longest `hello.client.instance_id` the daemon accepts.
    public static let instanceIDMaxBytes = 64

    /// The daemon's `validate_instance_id`: 1 to 64 bytes, no control
    /// characters. Any other value closes the connection with 1008.
    public static func isValidInstanceID(_ value: String) -> Bool {
        !value.isEmpty && value.utf8.count <= instanceIDMaxBytes
            && !value.unicodeScalars.contains { $0.properties.generalCategory == .control }
    }
}

/// The client's first frame on every `/ws` connection (`ControlHello`). The
/// daemon closes the connection with 1008 when nothing valid arrives within
/// 5 seconds.
public struct KoreControlHello: Encodable, Equatable, Sendable {
    /// `ClientSelfInfo`: what the client says about itself.
    public struct Client: Encodable, Equatable, Sendable {
        /// `app`, `cli`, `agent` or `other`.
        public var kind: String
        /// `macos`, `ios`, `linux`, `windows`, `freebsd`, `web` or `other`.
        public var platform: String?
        public var name: String?
        public var version: String?
        /// Keys the daemon's input dedup across reconnects, together with
        /// the principal. Stable for as long as `client_seq` keeps counting.
        public var instanceID: String

        public init(kind: String, platform: String?, name: String? = nil, version: String? = nil, instanceID: String) {
            self.kind = kind
            self.platform = platform
            self.name = name
            self.version = version
            self.instanceID = instanceID
        }

        /// Maps a v2.0 `client_kind` (`macos`, `ios`, `web`, `cli`) as the
        /// protocol says: the GUI kinds become `kind: app` with that
        /// platform, `cli` becomes `kind: cli`.
        public init(clientKind: String, name: String? = nil, version: String? = nil, instanceID: String) {
            switch clientKind {
            case "macos", "ios", "web": self.init(kind: "app", platform: clientKind, name: name, version: version, instanceID: instanceID)
            case "cli": self.init(kind: "cli", platform: nil, name: name, version: version, instanceID: instanceID)
            default: self.init(kind: "other", platform: nil, name: name, version: version, instanceID: instanceID)
            }
        }

        enum CodingKeys: String, CodingKey { case kind, platform, name, version, instanceID = "instance_id" }

        public func encode(to encoder: Encoder) throws {
            var c = encoder.container(keyedBy: CodingKeys.self)
            try c.encode(kind, forKey: .kind)
            try c.encodeIfPresent(platform, forKey: .platform)
            try c.encodeIfPresent(name, forKey: .name)
            try c.encodeIfPresent(version, forKey: .version)
            try c.encode(instanceID, forKey: .instanceID)
        }
    }

    public var apiRevision: UInt32
    public var apiMinRevision: UInt32
    /// From the last welcome, to resume the same client within its grace period.
    public var reconnectToken: String?
    /// The last event `seq` applied, so the daemon replays only what follows.
    public var lastSeq: UInt64?
    public var client: Client
    /// Optional features this client can use, such as `snapshot.ghostty.v1`.
    public var features: [String]
    public var vtABI: String?

    public init(client: Client, apiRevision: UInt32 = KoreControl.apiRevision,
                apiMinRevision: UInt32 = KoreControl.apiMinRevision,
                reconnectToken: String? = nil, lastSeq: UInt64? = nil,
                features: [String] = [], vtABI: String? = nil) {
        self.client = client
        self.apiRevision = apiRevision
        self.apiMinRevision = apiMinRevision
        self.reconnectToken = reconnectToken
        self.lastSeq = lastSeq
        self.features = features
        self.vtABI = vtABI
    }

    enum CodingKeys: String, CodingKey {
        case t, apiRevision = "api_revision", apiMinRevision = "api_min_revision"
        case reconnectToken = "reconnect_token", lastSeq = "last_seq", client, features, vtABI = "vt_abi"
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode("hello", forKey: .t)
        try c.encode(apiRevision, forKey: .apiRevision)
        try c.encode(apiMinRevision, forKey: .apiMinRevision)
        try c.encodeIfPresent(reconnectToken, forKey: .reconnectToken)
        try c.encodeIfPresent(lastSeq, forKey: .lastSeq)
        try c.encode(client, forKey: .client)
        if !features.isEmpty { try c.encode(features, forKey: .features) }
        try c.encodeIfPresent(vtABI, forKey: .vtABI)
    }

    /// The frame text.
    public func json() throws -> String {
        String(decoding: try JSONEncoder().encode(self), as: UTF8.self)
    }
}

/// The daemon's answer to `hello` (`ControlWelcome`), always the first text
/// frame it sends.
public struct KoreControlWelcome: Decodable, Equatable, Sendable {
    public struct Client: Decodable, Equatable, Sendable {
        /// The server-minted `client:<uuid>`.
        public var id: String
        /// Send it in the next `hello` to resume this client.
        public var reconnectToken: String
        /// A valid reconnect token kept the client.
        public var resumed: Bool
        /// Set when `resumed`: true when the events after `hello.last_seq`
        /// follow and `seq` continues; false when `seq` restarts at 1 and
        /// the client must bootstrap again.
        public var replayed: Bool?
        /// Set when `replayed`: the `seq` of the first replayed event.
        public var nextSeq: UInt64?

        enum CodingKeys: String, CodingKey {
            case id, reconnectToken = "reconnect_token", resumed, replayed, nextSeq = "next_seq"
        }

        public init(id: String, reconnectToken: String, resumed: Bool, replayed: Bool? = nil, nextSeq: UInt64? = nil) {
            self.id = id
            self.reconnectToken = reconnectToken
            self.resumed = resumed
            self.replayed = replayed
            self.nextSeq = nextSeq
        }
    }

    public struct Limits: Decodable, Equatable, Sendable {
        public var maxMessageBytes: Int
        public var eventBacklogBytes: Int

        enum CodingKeys: String, CodingKey { case maxMessageBytes = "max_message_bytes", eventBacklogBytes = "event_backlog_bytes" }

        public init(maxMessageBytes: Int = 1024 * 1024, eventBacklogBytes: Int = 8 * 1024 * 1024) {
            self.maxMessageBytes = maxMessageBytes
            self.eventBacklogBytes = eventBacklogBytes
        }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            maxMessageBytes = try c.decodeIfPresent(Int.self, forKey: .maxMessageBytes) ?? 1024 * 1024
            // A reader that gets none assumes 8 MiB.
            eventBacklogBytes = try c.decodeIfPresent(Int.self, forKey: .eventBacklogBytes) ?? 8 * 1024 * 1024
        }
    }

    public var protocolName: String
    /// The negotiated revision.
    public var apiRevision: UInt32
    public var apiServerRevision: UInt32?
    public var apiMinRevision: UInt32
    public var limits: Limits
    public var client: Client
    public var hostID: String
    public var nodeID: String?
    /// Changes whenever the daemon restarts; its dedup cache goes with it.
    public var bootID: String
    public var features: [String]

    enum CodingKeys: String, CodingKey {
        case protocolName = "protocol", apiRevision = "api_revision", apiServerRevision = "api_server_revision"
        case apiMinRevision = "api_min_revision", limits, client, hostID = "host_id", nodeID = "node_id"
        case bootID = "boot_id", features
    }

    public init(protocolName: String = KoreControl.protocolName, apiRevision: UInt32 = KoreControl.apiRevision,
                apiServerRevision: UInt32? = nil, apiMinRevision: UInt32 = KoreControl.apiMinRevision,
                limits: Limits = Limits(), client: Client, hostID: String, nodeID: String? = nil,
                bootID: String, features: [String] = []) {
        self.protocolName = protocolName
        self.apiRevision = apiRevision
        self.apiServerRevision = apiServerRevision
        self.apiMinRevision = apiMinRevision
        self.limits = limits
        self.client = client
        self.hostID = hostID
        self.nodeID = nodeID
        self.bootID = bootID
        self.features = features
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        protocolName = try c.decode(String.self, forKey: .protocolName)
        apiRevision = try c.decode(UInt32.self, forKey: .apiRevision)
        apiServerRevision = try c.decodeIfPresent(UInt32.self, forKey: .apiServerRevision)
        apiMinRevision = try c.decode(UInt32.self, forKey: .apiMinRevision)
        limits = try c.decodeIfPresent(Limits.self, forKey: .limits) ?? Limits()
        client = try c.decode(Client.self, forKey: .client)
        hostID = try c.decode(String.self, forKey: .hostID)
        nodeID = try c.decodeIfPresent(String.self, forKey: .nodeID)
        bootID = try c.decode(String.self, forKey: .bootID)
        features = try c.decodeIfPresent([String].self, forKey: .features) ?? []
    }

    /// Parses a `{"t":"welcome",...}` text frame; nil for any other frame.
    public static func parse(_ text: String) -> KoreControlWelcome? {
        let data = Data(text.utf8)
        guard let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              object["t"] as? String == "welcome" else { return nil }
        return try? JSONDecoder().decode(KoreControlWelcome.self, from: data)
    }
}

/// A session as `session.list` lists it.
public struct KoreSessionSummary: Codable, Equatable, Sendable {
    public var sessionID: String
    public var label: String

    enum CodingKeys: String, CodingKey { case sessionID = "session_id", label }

    public init(sessionID: String, label: String) {
        self.sessionID = sessionID
        self.label = label
    }
}

/// What a snapshot response covers (`SnapshotScope`).
public enum KoreControlScope: Hashable, Sendable {
    case sessionList
    case session(String)
}

/// One `{"t":"event","seq":N,"payload":{"type":...,"payload":...}}` frame.
public struct KoreControlEvent: Equatable, Sendable {
    /// Gapless from 1 per client.
    public let seq: UInt64
    /// The event's `type`; types this build doesn't know still count.
    public let type: String
    /// For `session_event`: the session and the inner event's type.
    public let sessionID: String?
    public let sessionEventType: String?
    /// The event's own `payload` (for `session_event`, the inner event's), as JSON.
    public let payload: Data

    public init(seq: UInt64, type: String, sessionID: String? = nil, sessionEventType: String? = nil, payload: Data = Data("{}".utf8)) {
        self.seq = seq
        self.type = type
        self.sessionID = sessionID
        self.sessionEventType = sessionEventType
        self.payload = payload
    }

    /// Parses an `event` frame already read as JSON; nil when it isn't one.
    public init?(json object: [String: Any]) {
        guard object["t"] as? String == "event", let seq = (object["seq"] as? NSNumber)?.uint64Value,
              let outer = object["payload"] as? [String: Any], let type = outer["type"] as? String else { return nil }
        self.seq = seq
        self.type = type
        let body = outer["payload"] as? [String: Any] ?? [:]
        if type == "session_event" {
            sessionID = body["session_id"] as? String
            let inner = body["event"] as? [String: Any] ?? [:]
            sessionEventType = inner["type"] as? String
            payload = Self.encode(inner["payload"])
        } else {
            sessionEventType = nil
            switch type {
            case "session_created": sessionID = (body["session"] as? [String: Any])?["session_id"] as? String
            default: sessionID = body["session_id"] as? String
            }
            payload = Self.encode(body)
        }
    }

    private static func encode(_ value: Any?) -> Data {
        guard let value, JSONSerialization.isValidJSONObject(value),
              let data = try? JSONSerialization.data(withJSONObject: value) else { return Data("{}".utf8) }
        return data
    }

    /// The snapshot whose response covers this event (`Event::snapshot_scope`).
    public var snapshotScope: KoreControlScope? {
        switch type {
        case "session_event": return sessionID.map(KoreControlScope.session)
        case "session_created", "session_destroyed", "session_moved": return .sessionList
        default: return nil
        }
    }

    /// Whether the event can change what the layout or the session roster
    /// shows: sessions, windows, blocks, views, host reachability.
    public var affectsLayout: Bool {
        switch type {
        case "session_created", "session_destroyed", "session_moved", "host_reachability_changed", "hosts_changed":
            return true
        case "session_event":
            switch sessionEventType {
            case "session_view_changed", "session_label_changed", "window_created", "window_closed",
                 "window_label_changed", "active_window_changed", "block_created", "block_closed",
                 "block_config_changed":
                return true
            default:
                return false
            }
        default:
            return false
        }
    }
}

/// An error a `response` carries (`RpcError`).
public struct KoreControlError: Decodable, Equatable, Sendable, Error {
    public var code: String
    public var message: String
    public var status: Int?

    public init(code: String, message: String, status: Int? = nil) {
        self.code = code
        self.message = message
        self.status = status
    }
}

/// One `{"t":"response","id":...,"seq":N,"payload"|"error":...}` frame.
public struct KoreControlResponse: Equatable, Sendable {
    public let id: String
    /// The `seq` of the last event queued before the state it describes.
    public let seq: UInt64
    public let payload: Data?
    public let error: KoreControlError?

    public init(id: String, seq: UInt64, payload: Data? = nil, error: KoreControlError? = nil) {
        self.id = id
        self.seq = seq
        self.payload = payload
        self.error = error
    }

    public init?(json object: [String: Any]) {
        guard object["t"] as? String == "response", let id = object["id"] as? String else { return nil }
        self.id = id
        seq = (object["seq"] as? NSNumber)?.uint64Value ?? 0
        if let value = object["payload"], JSONSerialization.isValidJSONObject(value) {
            payload = try? JSONSerialization.data(withJSONObject: value)
        } else {
            payload = nil
        }
        if let value = object["error"] as? [String: Any], let data = try? JSONSerialization.data(withJSONObject: value) {
            error = (try? JSONDecoder().decode(KoreControlError.self, from: data))
                ?? KoreControlError(code: "internal", message: "unreadable error")
        } else {
            error = nil
        }
    }
}

/// One `{"t":"request",...}` the client sends.
public struct KoreControlRequest: Equatable, Sendable {
    public let id: String
    public let method: String
    /// The payload object as JSON, or nil for none.
    public let payload: Data?

    public init(id: String, method: String, payload: Data? = nil) {
        self.id = id
        self.method = method
        self.payload = payload
    }

    /// The frame text.
    public func json() throws -> String {
        var object: [String: Any] = ["t": "request", "id": id, "method": method]
        if let payload { object["payload"] = try JSONSerialization.jsonObject(with: payload) }
        return String(decoding: try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys]), as: UTF8.self)
    }
}

/// The client side of one control client across its connections: the
/// reconnect token, the event `seq`, the `session.bootstrap` snapshot, and
/// the session list the events keep current.
///
/// Rules (PROTOCOL_V2.md "Control protocol and event stream", `SeqTracker`):
/// - Each `hello` after the first carries the last welcome's reconnect
///   token, and `last_seq` unless a gap made the position unusable.
/// - A welcome that is not a replay (a new client, `replayed: false`, or a
///   new `boot_id`) restarts `seq` at 1 and needs a new bootstrap.
/// - A replay continues `seq`; a bootstrap that never got its answer on the
///   dropped connection is sent again.
/// - Events of a scope the pending bootstrap covers are held until its
///   response, then dropped when at or below its `seq`.
public struct KoreControlState: Equatable, Sendable {
    public struct Welcome: Equatable, Sendable {
        /// The daemon restarted: its streams and its dedup cache are gone.
        public let bootChanged: Bool
        /// Send `session.bootstrap` before relying on events.
        public let needsBootstrap: Bool
        /// Events continue after the last one seen.
        public let replayed: Bool
    }

    public enum EventVerdict: Equatable, Sendable {
        /// Applied to the state; act on it.
        case apply
        /// Held until the pending bootstrap answers.
        case deferred
        /// Already seen or covered.
        case stale
        /// The gapless contract broke: reconnect and bootstrap again.
        case gap(expected: UInt64, got: UInt64)
    }

    public enum ResponseOutcome: Equatable, Sendable {
        /// The bootstrap snapshot was applied; then these held events.
        case bootstrapped(released: [KoreControlEvent])
        /// The bootstrap failed; held events were applied anyway.
        case bootstrapFailed(KoreControlError, released: [KoreControlEvent])
    }

    public static let bootstrapMethod = "session.bootstrap"

    public private(set) var bootID: String?
    public private(set) var clientID: String?
    public private(set) var reconnectToken: String?
    /// The last event `seq` counted on this client.
    public private(set) var lastSeq: UInt64 = 0
    public private(set) var serverFeatures: [String] = []
    public private(set) var sessions: [KoreSessionSummary] = []
    /// The `session.bootstrap` in flight on the current connection.
    public private(set) var bootstrapRequestID: String?
    /// A bootstrap was asked for and not answered, on this connection or one that dropped.
    public private(set) var bootstrapOwed = false
    /// Whether `lastSeq` may be offered as `hello.last_seq`.
    private var seqUsable = false
    private var deferred: [KoreControlEvent] = []
    private var nextRequest: UInt64 = 1

    public init() {}

    /// The `hello` for the next connection.
    public func hello(client: KoreControlHello.Client, features: [String] = [], vtABI: String? = nil) -> KoreControlHello {
        KoreControlHello(client: client, reconnectToken: reconnectToken,
                         lastSeq: reconnectToken != nil && seqUsable ? lastSeq : nil,
                         features: features, vtABI: vtABI)
    }

    public mutating func observe(welcome: KoreControlWelcome) -> Welcome {
        let bootChanged = bootID != nil && welcome.bootID != bootID
        bootID = welcome.bootID
        clientID = welcome.client.id
        reconnectToken = welcome.client.reconnectToken
        serverFeatures = welcome.features
        bootstrapRequestID = nil
        let replayed = !bootChanged && welcome.client.resumed && welcome.client.replayed == true && seqUsable
            && (welcome.client.nextSeq ?? lastSeq + 1) == lastSeq + 1
        if !replayed {
            lastSeq = 0
            deferred.removeAll()
            bootstrapOwed = true
        }
        seqUsable = true
        if bootChanged { sessions.removeAll() }
        return Welcome(bootChanged: bootChanged, needsBootstrap: bootstrapOwed, replayed: replayed)
    }

    /// Starts `session.bootstrap` with `event_scope: session`: the session
    /// list and every session's events except `block_event`, and the
    /// preferred (first) session attached.
    public mutating func beginBootstrap() -> KoreControlRequest {
        let id = "bootstrap-\(nextRequest)"
        nextRequest += 1
        bootstrapRequestID = id
        bootstrapOwed = true
        return KoreControlRequest(id: id, method: Self.bootstrapMethod, payload: Data(#"{"event_scope":"session"}"#.utf8))
    }

    public mutating func receive(_ event: KoreControlEvent) -> EventVerdict {
        if event.seq <= lastSeq { return .stale }
        guard event.seq == lastSeq + 1 else {
            seqUsable = false
            return .gap(expected: lastSeq + 1, got: event.seq)
        }
        lastSeq = event.seq
        if bootstrapOwed, event.snapshotScope != nil {
            deferred.append(event)
            return .deferred
        }
        apply(event)
        return .apply
    }

    /// Handles a response; nil when it doesn't answer the pending bootstrap.
    public mutating func receive(_ response: KoreControlResponse) -> ResponseOutcome? {
        guard let pending = bootstrapRequestID, response.id == pending else { return nil }
        bootstrapRequestID = nil
        bootstrapOwed = false
        let held = deferred
        deferred.removeAll()
        if let error = response.error {
            held.forEach { apply($0) }
            return .bootstrapFailed(error, released: held)
        }
        var covered: Set<KoreControlScope> = [.sessionList]
        if let payload = response.payload,
           let result = try? JSONDecoder().decode(BootstrapResult.self, from: payload) {
            sessions = result.attachAll.sessions
            for attached in [result.selectedSession].compactMap({ $0 }) + (result.attachedSessions ?? []) {
                covered.insert(.session(attached.session.sessionID))
            }
        }
        let released = held.filter { event in
            guard let scope = event.snapshotScope, covered.contains(scope) else { return true }
            return event.seq > response.seq
        }
        released.forEach { apply($0) }
        return .bootstrapped(released: released)
    }

    /// Forgets the client, keeping only the boot ID: the next hello starts a
    /// new client.
    public mutating func forgetClient() {
        let boot = bootID
        self = KoreControlState()
        bootID = boot
    }

    private mutating func apply(_ event: KoreControlEvent) {
        switch event.type {
        case "session_created":
            guard let created = try? JSONDecoder().decode(SessionCreated.self, from: event.payload) else { return }
            if !sessions.contains(where: { $0.sessionID == created.session.sessionID }) { sessions.append(created.session) }
        case "session_destroyed":
            guard let id = event.sessionID else { return }
            sessions.removeAll { $0.sessionID == id }
        case "session_moved":
            guard let moved = try? JSONDecoder().decode(SessionMoved.self, from: event.payload),
                  let index = sessions.firstIndex(where: { $0.sessionID == moved.sessionID }) else { return }
            let session = sessions.remove(at: index)
            if let before = moved.beforeSessionID, let target = sessions.firstIndex(where: { $0.sessionID == before }) {
                sessions.insert(session, at: target)
            } else {
                sessions.append(session)
            }
        case "session_event" where event.sessionEventType == "session_label_changed":
            guard let id = event.sessionID,
                  let label = try? JSONDecoder().decode(LabelPayload.self, from: event.payload),
                  let index = sessions.firstIndex(where: { $0.sessionID == id }) else { return }
            sessions[index].label = label.label
        default:
            break
        }
    }

    private struct BootstrapResult: Decodable {
        struct Attached: Decodable { let session: KoreSessionSummary }
        struct SessionList: Decodable { let sessions: [KoreSessionSummary] }
        let attachAll: SessionList
        let selectedSession: Attached?
        let attachedSessions: [Attached]?
        enum CodingKeys: String, CodingKey {
            case attachAll = "attach_all", selectedSession = "selected_session", attachedSessions = "attached_sessions"
        }
    }

    private struct SessionCreated: Decodable { let session: KoreSessionSummary }
    private struct SessionMoved: Decodable {
        let sessionID: String
        let beforeSessionID: String?
        enum CodingKeys: String, CodingKey { case sessionID = "session_id", beforeSessionID = "before_session_id" }
    }
    private struct LabelPayload: Decodable { let label: String }
}
