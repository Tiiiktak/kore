import Foundation

// MARK: - Cluster Sysinfo (`/api/v2/sysinfo`)

public struct KoreGpuMetric: Codable, Equatable, Sendable {
    public var util: UInt32
    public var memUsed: UInt32
    public var memTotal: UInt32

    public init(util: UInt32, memUsed: UInt32, memTotal: UInt32) {
        self.util = util
        self.memUsed = memUsed
        self.memTotal = memTotal
    }

    enum CodingKeys: String, CodingKey {
        case util
        case memUsed = "mem_used"
        case memTotal = "mem_total"
    }
}

public struct KoreNodeSysinfo: Codable, Equatable, Sendable, Identifiable {
    public var id: String { nodeIP }
    public var nodeIP: String
    public var load1: Double
    public var load5: Double
    public var load15: Double
    public var cpus: Int
    public var memTotalKB: UInt64
    public var memAvailKB: UInt64
    public var diskUsedKB: UInt64
    public var diskTotalKB: UInt64
    public var gpus: [KoreGpuMetric]
    public var koreVersion: String

    public init(
        nodeIP: String = "",
        load1: Double = 0,
        load5: Double = 0,
        load15: Double = 0,
        cpus: Int = 1,
        memTotalKB: UInt64 = 0,
        memAvailKB: UInt64 = 0,
        diskUsedKB: UInt64 = 0,
        diskTotalKB: UInt64 = 0,
        gpus: [KoreGpuMetric] = [],
        koreVersion: String = ""
    ) {
        self.nodeIP = nodeIP
        self.load1 = load1
        self.load5 = load5
        self.load15 = load15
        self.cpus = cpus
        self.memTotalKB = memTotalKB
        self.memAvailKB = memAvailKB
        self.diskUsedKB = diskUsedKB
        self.diskTotalKB = diskTotalKB
        self.gpus = gpus
        self.koreVersion = koreVersion
    }

    enum CodingKeys: String, CodingKey {
        case nodeIP = "node_ip"
        case load1, load5, load15, cpus
        case memTotalKB = "mem_total_kb"
        case memAvailKB = "mem_avail_kb"
        case diskUsedKB = "disk_used_kb"
        case diskTotalKB = "disk_total_kb"
        case gpus
        case koreVersion = "kore_version"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        nodeIP = try c.decodeIfPresent(String.self, forKey: .nodeIP) ?? ""
        load1 = try c.decodeIfPresent(Double.self, forKey: .load1) ?? 0
        load5 = try c.decodeIfPresent(Double.self, forKey: .load5) ?? 0
        load15 = try c.decodeIfPresent(Double.self, forKey: .load15) ?? 0
        cpus = try c.decodeIfPresent(Int.self, forKey: .cpus) ?? 1
        memTotalKB = try c.decodeIfPresent(UInt64.self, forKey: .memTotalKB) ?? 0
        memAvailKB = try c.decodeIfPresent(UInt64.self, forKey: .memAvailKB) ?? 0
        diskUsedKB = try c.decodeIfPresent(UInt64.self, forKey: .diskUsedKB) ?? 0
        diskTotalKB = try c.decodeIfPresent(UInt64.self, forKey: .diskTotalKB) ?? 0
        gpus = try c.decodeIfPresent([KoreGpuMetric].self, forKey: .gpus) ?? []
        koreVersion = try c.decodeIfPresent(String.self, forKey: .koreVersion) ?? ""
    }
}

public struct KoreSysinfoResponse: Codable, Equatable, Sendable {
    public var ok: Bool
    public var at: UInt64
    public var nodes: [String: KoreNodeSysinfo]

    public init(ok: Bool = true, at: UInt64 = 0, nodes: [String: KoreNodeSysinfo] = [:]) {
        self.ok = ok
        self.at = at
        self.nodes = nodes
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ok = try c.decodeIfPresent(Bool.self, forKey: .ok) ?? true
        at = try c.decodeIfPresent(UInt64.self, forKey: .at) ?? 0
        let rawNodes = try c.decodeIfPresent([String: KoreNodeSysinfo].self, forKey: .nodes) ?? [:]
        var keyed: [String: KoreNodeSysinfo] = [:]
        for (ip, var metrics) in rawNodes {
            if metrics.nodeIP.isEmpty { metrics.nodeIP = ip }
            keyed[ip] = metrics
        }
        nodes = keyed
    }
}

// MARK: - Cluster Roster (`/api/v2/roster`)

public struct KoreRosterNode: Codable, Equatable, Sendable, Identifiable {
    public var id: String { nodeIP }
    public var nodeIP: String
    public var isSelf: Bool
    public var hostname: String
    public var agentStarted: UInt64?
    public var pid: UInt32?

    public init(nodeIP: String, isSelf: Bool = false, hostname: String = "", agentStarted: UInt64? = nil, pid: UInt32? = nil) {
        self.nodeIP = nodeIP
        self.isSelf = isSelf
        self.hostname = hostname
        self.agentStarted = agentStarted
        self.pid = pid
    }

    enum CodingKeys: String, CodingKey {
        case nodeIP = "node_ip"
        case isSelf = "self"
        case hostname
        case agentStarted = "agent_started"
        case pid
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        nodeIP = try c.decodeIfPresent(String.self, forKey: .nodeIP) ?? ""
        isSelf = try c.decodeIfPresent(Bool.self, forKey: .isSelf) ?? false
        hostname = try c.decodeIfPresent(String.self, forKey: .hostname) ?? ""
        agentStarted = try c.decodeIfPresent(UInt64.self, forKey: .agentStarted)
        pid = try c.decodeIfPresent(UInt32.self, forKey: .pid)
    }
}

public struct KoreRosterLabelEntry: Codable, Equatable, Sendable {
    public var name: String
    public var icon: String

    public init(name: String, icon: String = "") {
        self.name = name
        self.icon = icon
    }
}

public struct KoreRosterLabels: Codable, Equatable, Sendable {
    public var nodes: [String: KoreRosterLabelEntry]
    public var sessions: [String: KoreRosterLabelEntry]

    public init(nodes: [String: KoreRosterLabelEntry] = [:], sessions: [String: KoreRosterLabelEntry] = [:]) {
        self.nodes = nodes
        self.sessions = sessions
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        nodes = try c.decodeIfPresent([String: KoreRosterLabelEntry].self, forKey: .nodes) ?? [:]
        sessions = try c.decodeIfPresent([String: KoreRosterLabelEntry].self, forKey: .sessions) ?? [:]
    }
}

public struct KoreRosterSession: Codable, Equatable, Sendable, Identifiable {
    public var id: String { entityID.isEmpty ? "\(nodeIP)::\(name)" : entityID }
    public var name: String
    public var nodeIP: String
    public var state: String
    public var stateSince: UInt64
    public var writable: Bool
    public var cwd: String
    public var title: String
    public var generatedTitle: String
    public var provider: String
    public var fgProcess: String
    public var entityID: String
    public var ephemeral: Bool
    public var dormant: Bool

    public init(
        name: String,
        nodeIP: String = "",
        state: String = "idle",
        stateSince: UInt64 = 0,
        writable: Bool = true,
        cwd: String = "",
        title: String = "",
        generatedTitle: String = "",
        provider: String = "shell",
        fgProcess: String = "",
        entityID: String = "",
        ephemeral: Bool = false,
        dormant: Bool = false
    ) {
        self.name = name
        self.nodeIP = nodeIP
        self.state = state
        self.stateSince = stateSince
        self.writable = writable
        self.cwd = cwd
        self.title = title
        self.generatedTitle = generatedTitle
        self.provider = provider
        self.fgProcess = fgProcess
        self.entityID = entityID
        self.ephemeral = ephemeral
        self.dormant = dormant
    }

    enum CodingKeys: String, CodingKey {
        case name
        case nodeIP = "node_ip"
        case state
        case stateSince = "state_since"
        case writable, cwd, title
        case generatedTitle = "generated_title"
        case provider
        case detectedProvider = "detected_provider"
        case fgProcess = "fg_process"
        case entityID = "entity_id"
        case ephemeral, dormant
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        nodeIP = try c.decodeIfPresent(String.self, forKey: .nodeIP) ?? ""
        state = try c.decodeIfPresent(String.self, forKey: .state) ?? "idle"
        stateSince = try c.decodeIfPresent(UInt64.self, forKey: .stateSince) ?? 0
        writable = try c.decodeIfPresent(Bool.self, forKey: .writable) ?? true
        cwd = try c.decodeIfPresent(String.self, forKey: .cwd) ?? ""
        title = try c.decodeIfPresent(String.self, forKey: .title) ?? ""
        generatedTitle = try c.decodeIfPresent(String.self, forKey: .generatedTitle) ?? ""
        let p = try c.decodeIfPresent(String.self, forKey: .provider)
        let dp = try c.decodeIfPresent(String.self, forKey: .detectedProvider)
        provider = p ?? dp ?? "shell"
        fgProcess = try c.decodeIfPresent(String.self, forKey: .fgProcess) ?? ""
        entityID = try c.decodeIfPresent(String.self, forKey: .entityID) ?? ""
        ephemeral = try c.decodeIfPresent(Bool.self, forKey: .ephemeral) ?? false
        dormant = try c.decodeIfPresent(Bool.self, forKey: .dormant) ?? false
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(name, forKey: .name)
        try c.encode(nodeIP, forKey: .nodeIP)
        try c.encode(state, forKey: .state)
        try c.encode(stateSince, forKey: .stateSince)
        try c.encode(writable, forKey: .writable)
        try c.encode(cwd, forKey: .cwd)
        try c.encode(title, forKey: .title)
        try c.encode(generatedTitle, forKey: .generatedTitle)
        try c.encode(provider, forKey: .provider)
        try c.encode(fgProcess, forKey: .fgProcess)
        try c.encode(entityID, forKey: .entityID)
        try c.encode(ephemeral, forKey: .ephemeral)
        try c.encode(dormant, forKey: .dormant)
    }
}

public struct KoreRosterSnapshot: Codable, Equatable, Sendable {
    public var ok: Bool
    public var sessions: [KoreRosterSession]
    public var nodes: [KoreRosterNode]
    public var prefix: String
    public var version: String
    public var labels: KoreRosterLabels
    public var stale: Bool
    public var fetchedAt: UInt64
    public var sessionCount: Int
    public var unreachableNodes: [String]

    public init(
        ok: Bool = true,
        sessions: [KoreRosterSession] = [],
        nodes: [KoreRosterNode] = [],
        prefix: String = "kore-",
        version: String = "",
        labels: KoreRosterLabels = KoreRosterLabels(),
        stale: Bool = false,
        fetchedAt: UInt64 = 0,
        sessionCount: Int = 0,
        unreachableNodes: [String] = []
    ) {
        self.ok = ok
        self.sessions = sessions
        self.nodes = nodes
        self.prefix = prefix
        self.version = version
        self.labels = labels
        self.stale = stale
        self.fetchedAt = fetchedAt
        self.sessionCount = sessionCount
        self.unreachableNodes = unreachableNodes
    }

    enum CodingKeys: String, CodingKey {
        case ok, sessions, nodes, prefix, version, labels, stale
        case fetchedAt = "fetched_at"
        case sessionCount = "session_count"
        case unreachableNodes = "unreachable_nodes"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ok = try c.decodeIfPresent(Bool.self, forKey: .ok) ?? true
        sessions = try c.decodeIfPresent([KoreRosterSession].self, forKey: .sessions) ?? []
        nodes = try c.decodeIfPresent([KoreRosterNode].self, forKey: .nodes) ?? []
        prefix = try c.decodeIfPresent(String.self, forKey: .prefix) ?? "kore-"
        version = try c.decodeIfPresent(String.self, forKey: .version) ?? ""
        labels = try c.decodeIfPresent(KoreRosterLabels.self, forKey: .labels) ?? KoreRosterLabels()
        stale = try c.decodeIfPresent(Bool.self, forKey: .stale) ?? false
        fetchedAt = try c.decodeIfPresent(UInt64.self, forKey: .fetchedAt) ?? 0
        sessionCount = try c.decodeIfPresent(Int.self, forKey: .sessionCount) ?? sessions.count
        unreachableNodes = try c.decodeIfPresent([String].self, forKey: .unreachableNodes) ?? []
    }
}

// MARK: - Pairing Mint & Paired Devices (`/api/v2/pair*`)

public struct KorePairingMintRequest: Codable, Equatable, Sendable {
    public var name: String?
    public var ttlS: UInt64?
    public var addrs: [String]
    public var transport: String?
    public var scope: [String]

    public init(name: String? = nil, ttlS: UInt64? = 300, addrs: [String] = [], transport: String? = nil, scope: [String] = []) {
        self.name = name
        self.ttlS = ttlS
        self.addrs = addrs
        self.transport = transport
        self.scope = scope
    }

    enum CodingKeys: String, CodingKey {
        case name
        case ttlS = "ttl_s"
        case addrs, transport, scope
    }
}

public struct KorePairingMintResult: Codable, Equatable, Sendable {
    public var ok: Bool
    public var sessionID: String
    public var code: String
    public var verifyCode: String
    public var uri: String
    public var qrText: String
    public var expiresAt: UInt64
    public var ttlS: UInt64
    public var addrs: [String]
    public var tlsFingerprint: String?

    public init(
        ok: Bool = true,
        sessionID: String,
        code: String,
        verifyCode: String,
        uri: String,
        qrText: String = "",
        expiresAt: UInt64,
        ttlS: UInt64,
        addrs: [String] = [],
        tlsFingerprint: String? = nil
    ) {
        self.ok = ok
        self.sessionID = sessionID
        self.code = code
        self.verifyCode = verifyCode
        self.uri = uri
        self.qrText = qrText
        self.expiresAt = expiresAt
        self.ttlS = ttlS
        self.addrs = addrs
        self.tlsFingerprint = tlsFingerprint
    }

    enum CodingKeys: String, CodingKey {
        case ok
        case sessionID = "session_id"
        case code
        case verifyCode = "verify_code"
        case uri
        case qrText = "qr_text"
        case expiresAt = "expires_at"
        case ttlS = "ttl_s"
        case addrs
        case tlsFingerprint = "tls_fingerprint"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ok = try c.decodeIfPresent(Bool.self, forKey: .ok) ?? true
        sessionID = try c.decodeIfPresent(String.self, forKey: .sessionID) ?? ""
        code = try c.decode(String.self, forKey: .code)
        verifyCode = try c.decodeIfPresent(String.self, forKey: .verifyCode) ?? ""
        uri = try c.decode(String.self, forKey: .uri)
        qrText = try c.decodeIfPresent(String.self, forKey: .qrText) ?? ""
        expiresAt = try c.decodeIfPresent(UInt64.self, forKey: .expiresAt) ?? 0
        ttlS = try c.decodeIfPresent(UInt64.self, forKey: .ttlS) ?? 300
        addrs = try c.decodeIfPresent([String].self, forKey: .addrs) ?? []
        tlsFingerprint = try c.decodeIfPresent(String.self, forKey: .tlsFingerprint)
    }
}

public struct KorePairedDevice: Codable, Equatable, Sendable, Identifiable {
    public var id: String { tokenID }
    public var tokenID: String
    public var deviceName: String
    public var clientKind: String
    public var scope: [String]
    public var createdAt: UInt64
    public var lastUsedAt: UInt64

    public init(
        tokenID: String,
        deviceName: String,
        clientKind: String = "cli",
        scope: [String] = [],
        createdAt: UInt64 = 0,
        lastUsedAt: UInt64 = 0
    ) {
        self.tokenID = tokenID
        self.deviceName = deviceName
        self.clientKind = clientKind
        self.scope = scope
        self.createdAt = createdAt
        self.lastUsedAt = lastUsedAt
    }

    enum CodingKeys: String, CodingKey {
        case tokenID = "token_id"
        case deviceName = "device_name"
        case clientKind = "client_kind"
        case scope
        case createdAt = "created_at"
        case lastUsedAt = "last_used_at"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        tokenID = try c.decode(String.self, forKey: .tokenID)
        deviceName = try c.decodeIfPresent(String.self, forKey: .deviceName) ?? "Kore Client"
        clientKind = try c.decodeIfPresent(String.self, forKey: .clientKind) ?? "cli"
        scope = try c.decodeIfPresent([String].self, forKey: .scope) ?? []
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        lastUsedAt = try c.decodeIfPresent(UInt64.self, forKey: .lastUsedAt) ?? 0
    }
}

// MARK: - Port Forwards / Tunnels (`/api/v2/tunnels`)

public struct KoreTunnelRecord: Codable, Equatable, Sendable, Identifiable {
    public var id: String
    public var listenPort: UInt16
    public var targetHost: String
    public var targetPort: UInt16
    public var nodeIP: String
    public var active: Bool
    public var bytesTx: UInt64
    public var bytesRx: UInt64
    public var createdAt: UInt64

    public init(
        id: String,
        listenPort: UInt16,
        targetHost: String,
        targetPort: UInt16,
        nodeIP: String = "",
        active: Bool = true,
        bytesTx: UInt64 = 0,
        bytesRx: UInt64 = 0,
        createdAt: UInt64 = 0
    ) {
        self.id = id
        self.listenPort = listenPort
        self.targetHost = targetHost
        self.targetPort = targetPort
        self.nodeIP = nodeIP
        self.active = active
        self.bytesTx = bytesTx
        self.bytesRx = bytesRx
        self.createdAt = createdAt
    }

    enum CodingKeys: String, CodingKey {
        case id
        case listenPort = "listen_port"
        case targetHost = "target_host"
        case targetPort = "target_port"
        case nodeIP = "node_ip"
        case active
        case bytesTx = "bytes_tx"
        case bytesRx = "bytes_rx"
        case createdAt = "created_at"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        listenPort = try c.decode(UInt16.self, forKey: .listenPort)
        targetHost = try c.decodeIfPresent(String.self, forKey: .targetHost) ?? "127.0.0.1"
        targetPort = try c.decode(UInt16.self, forKey: .targetPort)
        nodeIP = try c.decodeIfPresent(String.self, forKey: .nodeIP) ?? ""
        active = try c.decodeIfPresent(Bool.self, forKey: .active) ?? true
        bytesTx = try c.decodeIfPresent(UInt64.self, forKey: .bytesTx) ?? 0
        bytesRx = try c.decodeIfPresent(UInt64.self, forKey: .bytesRx) ?? 0
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
    }
}

// MARK: - Session Shares (`/api/v2/shares`)

public struct KoreShareRecord: Codable, Equatable, Sendable, Identifiable {
    public var id: String
    public var nodeIP: String
    public var name: String
    public var scope: String
    public var mode: String
    public var defaultView: String
    public var label: String
    public var createdAt: UInt64
    public var expiresAt: UInt64
    public var token: String?
    public var sessionID: String?
    public var blockID: String?

    public init(
        id: String,
        nodeIP: String = "",
        name: String,
        scope: String = "read",
        mode: String = "terminal",
        defaultView: String = "terminal",
        label: String = "",
        createdAt: UInt64 = 0,
        expiresAt: UInt64 = 0,
        token: String? = nil,
        sessionID: String? = nil,
        blockID: String? = nil
    ) {
        self.id = id
        self.nodeIP = nodeIP
        self.name = name
        self.scope = scope
        self.mode = mode
        self.defaultView = defaultView
        self.label = label
        self.createdAt = createdAt
        self.expiresAt = expiresAt
        self.token = token
        self.sessionID = sessionID
        self.blockID = blockID
    }

    enum CodingKeys: String, CodingKey {
        case id
        case nodeIP = "node_ip"
        case name, scope, mode
        case defaultView = "default_view"
        case label
        case createdAt = "created_at"
        case expiresAt = "expires_at"
        case token
        case sessionID = "session_id"
        case blockID = "block_id"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        nodeIP = try c.decodeIfPresent(String.self, forKey: .nodeIP) ?? ""
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        scope = try c.decodeIfPresent(String.self, forKey: .scope) ?? "read"
        mode = try c.decodeIfPresent(String.self, forKey: .mode) ?? "terminal"
        defaultView = try c.decodeIfPresent(String.self, forKey: .defaultView) ?? "terminal"
        label = try c.decodeIfPresent(String.self, forKey: .label) ?? ""
        createdAt = try c.decodeIfPresent(UInt64.self, forKey: .createdAt) ?? 0
        expiresAt = try c.decodeIfPresent(UInt64.self, forKey: .expiresAt) ?? 0
        token = try c.decodeIfPresent(String.self, forKey: .token)
        sessionID = try c.decodeIfPresent(String.self, forKey: .sessionID)
        blockID = try c.decodeIfPresent(String.self, forKey: .blockID)
    }
}

// MARK: - Remote Filesystem Aux Models (`/api/v2/fs/*`)

public struct KoreFSRoot: Codable, Equatable, Sendable, Identifiable {
    public var id: String { path }
    public var label: String
    public var path: String

    public init(label: String, path: String) {
        self.label = label
        self.path = path
    }
}

public struct KoreFSSearchItem: Codable, Equatable, Sendable, Identifiable {
    public var id: String { path }
    public var path: String
    public var rel: String
    public var name: String
    public var kind: String

    public init(path: String, rel: String, name: String, kind: String) {
        self.path = path
        self.rel = rel
        self.name = name
        self.kind = kind
    }
}

// MARK: - Daemon & Notification Config (`/api/v2/config`, `/api/v2/notify/*`)

public struct KoreNotifyChannel: Codable, Equatable, Sendable, Identifiable {
    public var id: String
    public var name: String
    public var kind: String
    public var enabled: Bool
    public var url: String?
    public var events: [String]

    public init(id: String, name: String = "", kind: String = "webhook", enabled: Bool = true, url: String? = nil, events: [String] = []) {
        self.id = id
        self.name = name
        self.kind = kind
        self.enabled = enabled
        self.url = url
        self.events = events
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decodeIfPresent(String.self, forKey: .id) ?? UUID().uuidString
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? "webhook"
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
        url = try c.decodeIfPresent(String.self, forKey: .url)
        events = try c.decodeIfPresent([String].self, forKey: .events) ?? []
    }
}

public struct KoreNotifyConfig: Codable, Equatable, Sendable {
    public var enabled: Bool
    public var channels: [KoreNotifyChannel]
    public var extra: [String: KoreJSONValue]

    public init(enabled: Bool = false, channels: [KoreNotifyChannel] = [], extra: [String: KoreJSONValue] = [:]) {
        self.enabled = enabled
        self.channels = channels
        self.extra = extra
    }

    enum CodingKeys: String, CodingKey {
        case enabled, channels
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        channels = try c.decodeIfPresent([KoreNotifyChannel].self, forKey: .channels) ?? []
        if let dict = try? decoder.singleValueContainer().decode([String: KoreJSONValue].self) {
            var rem = dict
            rem.removeValue(forKey: "enabled")
            rem.removeValue(forKey: "channels")
            extra = rem
        } else {
            extra = [:]
        }
    }

    public func encode(to encoder: Encoder) throws {
        var obj = extra
        obj["enabled"] = .bool(enabled)
        let chData = try JSONEncoder().encode(channels)
        if let chVal = try? JSONDecoder().decode(KoreJSONValue.self, from: chData) {
            obj["channels"] = chVal
        }
        var single = encoder.singleValueContainer()
        try single.encode(obj)
    }
}

// MARK: - Server Status & Version (`server.status`, `server.version`)

public struct KoreServerConfigStatus: Codable, Equatable, Sendable {
    public var generation: UInt64
    public var hash: String

    public init(generation: UInt64 = 0, hash: String = "") {
        self.generation = generation
        self.hash = hash
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        generation = try c.decodeIfPresent(UInt64.self, forKey: .generation) ?? 0
        hash = try c.decodeIfPresent(String.self, forKey: .hash) ?? ""
    }
}

public struct KoreServerListener: Codable, Equatable, Sendable, Identifiable {
    public var id: String { "\(transport)::\(endpoint)" }
    public var endpoint: String
    public var transport: String
    public var addresses: [String]
    public var admission: String?
    public var primary: Bool?

    public init(endpoint: String, transport: String, addresses: [String] = [], admission: String? = nil, primary: Bool? = nil) {
        self.endpoint = endpoint
        self.transport = transport
        self.addresses = addresses
        self.admission = admission
        self.primary = primary
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        endpoint = try c.decodeIfPresent(String.self, forKey: .endpoint) ?? ""
        transport = try c.decodeIfPresent(String.self, forKey: .transport) ?? ""
        addresses = try c.decodeIfPresent([String].self, forKey: .addresses) ?? []
        admission = try c.decodeIfPresent(String.self, forKey: .admission)
        primary = try c.decodeIfPresent(Bool.self, forKey: .primary)
    }
}

public struct KoreServerStatus: Codable, Equatable, Sendable {
    public var pid: Int64
    public var instanceID: String
    public var hostID: String
    public var startedAt: String
    public var exitEmpty: Bool
    public var sessionCount: UInt64
    public var config: KoreServerConfigStatus
    public var apiRevision: UInt32?
    public var apiMinRevision: UInt32?
    public var listeners: [KoreServerListener]
    public var tailscale: KoreJSONValue?
    public var pairing: KoreJSONValue?
    public var version: String?
    public var bootID: String?
    public var nodeID: String?
    public var foreignBlocks: UInt64?

    public init(
        pid: Int64 = 0,
        instanceID: String = "",
        hostID: String = "",
        startedAt: String = "",
        exitEmpty: Bool = false,
        sessionCount: UInt64 = 0,
        config: KoreServerConfigStatus = KoreServerConfigStatus(),
        apiRevision: UInt32? = nil,
        apiMinRevision: UInt32? = nil,
        listeners: [KoreServerListener] = [],
        tailscale: KoreJSONValue? = nil,
        pairing: KoreJSONValue? = nil,
        version: String? = nil,
        bootID: String? = nil,
        nodeID: String? = nil,
        foreignBlocks: UInt64? = nil
    ) {
        self.pid = pid
        self.instanceID = instanceID
        self.hostID = hostID
        self.startedAt = startedAt
        self.exitEmpty = exitEmpty
        self.sessionCount = sessionCount
        self.config = config
        self.apiRevision = apiRevision
        self.apiMinRevision = apiMinRevision
        self.listeners = listeners
        self.tailscale = tailscale
        self.pairing = pairing
        self.version = version
        self.bootID = bootID
        self.nodeID = nodeID
        self.foreignBlocks = foreignBlocks
    }

    enum CodingKeys: String, CodingKey {
        case pid
        case instanceID = "instance_id"
        case hostID = "host_id"
        case startedAt = "started_at"
        case exitEmpty = "exit_empty"
        case sessionCount = "session_count"
        case config
        case apiRevision = "api_revision"
        case apiMinRevision = "api_min_revision"
        case listeners, tailscale, pairing, version
        case bootID = "boot_id"
        case nodeID = "node_id"
        case foreignBlocks = "foreign_blocks"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        pid = try c.decodeIfPresent(Int64.self, forKey: .pid) ?? 0
        instanceID = try c.decodeIfPresent(String.self, forKey: .instanceID) ?? ""
        hostID = try c.decodeIfPresent(String.self, forKey: .hostID) ?? ""
        startedAt = try c.decodeIfPresent(String.self, forKey: .startedAt) ?? ""
        exitEmpty = try c.decodeIfPresent(Bool.self, forKey: .exitEmpty) ?? false
        sessionCount = try c.decodeIfPresent(UInt64.self, forKey: .sessionCount) ?? 0
        config = try c.decodeIfPresent(KoreServerConfigStatus.self, forKey: .config) ?? KoreServerConfigStatus()
        apiRevision = try c.decodeIfPresent(UInt32.self, forKey: .apiRevision)
        apiMinRevision = try c.decodeIfPresent(UInt32.self, forKey: .apiMinRevision)
        listeners = try c.decodeIfPresent([KoreServerListener].self, forKey: .listeners) ?? []
        tailscale = try c.decodeIfPresent(KoreJSONValue.self, forKey: .tailscale)
        pairing = try c.decodeIfPresent(KoreJSONValue.self, forKey: .pairing)
        version = try c.decodeIfPresent(String.self, forKey: .version)
        bootID = try c.decodeIfPresent(String.self, forKey: .bootID)
        nodeID = try c.decodeIfPresent(String.self, forKey: .nodeID)
        foreignBlocks = try c.decodeIfPresent(UInt64.self, forKey: .foreignBlocks)
    }

    /// Convenience summary of `pairing.state` (e.g. `"on"` / `"off"`).
    public var pairingState: String? {
        guard case .object(let map) = pairing, case .string(let s) = map["state"] else { return nil }
        return s
    }

    /// Convenience summary of `tailscale.state` if present.
    public var tailscaleState: String? {
        guard case .object(let map) = tailscale, case .string(let s) = map["state"] else { return nil }
        return s
    }
}

public struct KoreServerVersion: Codable, Equatable, Sendable {
    public var rexVersion: String
    public var platform: String
    public var dirty: Bool
    public var commit: String?
    public var builtAt: String?
    public var apiRevision: UInt32?
    public var apiMinRevision: UInt32?

    public init(
        rexVersion: String,
        platform: String,
        dirty: Bool = false,
        commit: String? = nil,
        builtAt: String? = nil,
        apiRevision: UInt32? = nil,
        apiMinRevision: UInt32? = nil
    ) {
        self.rexVersion = rexVersion
        self.platform = platform
        self.dirty = dirty
        self.commit = commit
        self.builtAt = builtAt
        self.apiRevision = apiRevision
        self.apiMinRevision = apiMinRevision
    }

    enum CodingKeys: String, CodingKey {
        case rexVersion = "rex_version"
        case platform, dirty, commit
        case builtAt = "built_at"
        case apiRevision = "api_revision"
        case apiMinRevision = "api_min_revision"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        rexVersion = try c.decodeIfPresent(String.self, forKey: .rexVersion) ?? ""
        platform = try c.decodeIfPresent(String.self, forKey: .platform) ?? ""
        dirty = try c.decodeIfPresent(Bool.self, forKey: .dirty) ?? false
        commit = try c.decodeIfPresent(String.self, forKey: .commit)
        builtAt = try c.decodeIfPresent(String.self, forKey: .builtAt)
        apiRevision = try c.decodeIfPresent(UInt32.self, forKey: .apiRevision)
        apiMinRevision = try c.decodeIfPresent(UInt32.self, forKey: .apiMinRevision)
    }
}

// MARK: - KoreObjectAPI Full Daemon Extensions

public extension KoreObjectAPI {
    // MARK: Cluster Sysinfo & Roster

    /// `GET /api/v2/sysinfo`
    func sysinfo(localOnly: Bool = false) async throws -> [KoreNodeSysinfo] {
        let path = localOnly ? "/api/v2/sysinfo?local=1" : "/api/v2/sysinfo"
        let resp = try JSONDecoder().decode(KoreSysinfoResponse.self, from: await http.send(path: path))
        return resp.nodes.values.sorted { $0.nodeIP < $1.nodeIP }
    }

    /// `GET /api/v2/roster`
    func roster(localOnly: Bool = false) async throws -> KoreRosterSnapshot {
        let path = localOnly ? "/api/v2/roster?local=1" : "/api/v2/roster"
        return try JSONDecoder().decode(KoreRosterSnapshot.self, from: await http.send(path: path))
    }

    // MARK: Pairing & Paired Devices

    /// `POST /api/v2/pair`
    func createPairingSession(
        name: String? = nil,
        ttlSeconds: UInt64 = 300,
        addrs: [String] = [],
        transport: String? = nil,
        scope: [String] = []
    ) async throws -> KorePairingMintResult {
        let req = KorePairingMintRequest(name: name, ttlS: ttlSeconds, addrs: addrs, transport: transport, scope: scope)
        let body = try JSONEncoder().encode(req)
        let data = try await http.send(path: "/api/v2/pair", method: "POST", body: body)
        return try JSONDecoder().decode(KorePairingMintResult.self, from: data)
    }

    /// `GET /api/v2/pair/devices`
    func pairedDevices() async throws -> [KorePairedDevice] {
        struct Response: Decodable { let devices: [KorePairedDevice]? }
        let data = try await http.send(path: "/api/v2/pair/devices")
        return try JSONDecoder().decode(Response.self, from: data).devices ?? []
    }

    /// `POST /api/v2/pair/revoke`
    func revokePairedDevice(id: String) async throws {
        let body = try JSONEncoder().encode(["token_id": id])
        _ = try await http.send(path: "/api/v2/pair/revoke", method: "POST", body: body)
    }

    // MARK: Port Forwards / Tunnels

    /// `GET /api/v2/tunnels`
    func listTunnels(nodeIP: String? = nil) async throws -> [KoreTunnelRecord] {
        struct Response: Decodable { let tunnels: [KoreTunnelRecord]? }
        var path = "/api/v2/tunnels"
        if let nodeIP, !nodeIP.isEmpty {
            var comps = URLComponents()
            comps.queryItems = [URLQueryItem(name: "node_ip", value: nodeIP)]
            if let q = comps.percentEncodedQuery { path += "?\(q)" }
        }
        let data = try await http.send(path: path)
        return try JSONDecoder().decode(Response.self, from: data).tunnels ?? []
    }

    /// `POST /api/v2/tunnels` (`action: "create"`)
    func createTunnel(
        listenPort: UInt16,
        targetHost: String = "127.0.0.1",
        targetPort: UInt16,
        nodeIP: String? = nil
    ) async throws -> KoreTunnelRecord {
        struct Response: Decodable { let tunnel: KoreTunnelRecord }
        var payload: [String: KoreJSONValue] = [
            "action": .string("create"),
            "listen_port": .number(Double(listenPort)),
            "target_host": .string(targetHost),
            "target_port": .number(Double(targetPort)),
        ]
        if let nodeIP, !nodeIP.isEmpty { payload["node_ip"] = .string(nodeIP) }
        let body = try JSONEncoder().encode(KoreJSONValue.object(payload))
        let data = try await http.send(path: "/api/v2/tunnels", method: "POST", body: body)
        return try JSONDecoder().decode(Response.self, from: data).tunnel
    }

    /// `POST /api/v2/tunnels` (`action: "delete"`)
    func deleteTunnel(id: String, nodeIP: String? = nil) async throws {
        var payload: [String: KoreJSONValue] = [
            "action": .string("delete"),
            "id": .string(id),
        ]
        if let nodeIP, !nodeIP.isEmpty { payload["node_ip"] = .string(nodeIP) }
        let body = try JSONEncoder().encode(KoreJSONValue.object(payload))
        _ = try await http.send(path: "/api/v2/tunnels", method: "POST", body: body)
    }

    // MARK: Session Shares

    /// `GET /api/v2/shares`
    func listShares(nodeIP: String? = nil, name: String? = nil) async throws -> [KoreShareRecord] {
        struct Response: Decodable { let shares: [KoreShareRecord]? }
        var items: [URLQueryItem] = []
        if let nodeIP, !nodeIP.isEmpty { items.append(URLQueryItem(name: "node_ip", value: nodeIP)) }
        if let name, !name.isEmpty { items.append(URLQueryItem(name: "name", value: name)) }
        var path = "/api/v2/shares"
        if !items.isEmpty {
            var comps = URLComponents()
            comps.queryItems = items
            if let q = comps.percentEncodedQuery { path += "?\(q)" }
        }
        let data = try await http.send(path: path)
        return try JSONDecoder().decode(Response.self, from: data).shares ?? []
    }

    /// `POST /api/v2/shares`
    func createShare(
        sessionKey: String,
        blockID: String? = nil,
        mode: String = "terminal",
        ttlSeconds: UInt64 = 3600,
        label: String = ""
    ) async throws -> KoreShareRecord {
        struct Response: Decodable { let share: KoreShareRecord }
        var payload: [String: KoreJSONValue] = [
            "name": .string(sessionKey),
            "mode": .string(mode),
            "ttl_s": .number(Double(ttlSeconds)),
            "label": .string(label),
        ]
        if let blockID, !blockID.isEmpty {
            payload["block_id"] = .string(blockID)
            payload["session_id"] = .string(sessionKey)
        }
        let body = try JSONEncoder().encode(KoreJSONValue.object(payload))
        let data = try await http.send(path: "/api/v2/shares", method: "POST", body: body)
        return try JSONDecoder().decode(Response.self, from: data).share
    }

    /// `POST /api/v2/shares/revoke`
    func deleteShare(id: String) async throws {
        let body = try JSONEncoder().encode(["id": id])
        _ = try await http.send(path: "/api/v2/shares/revoke", method: "POST", body: body)
    }

    // MARK: Remote Filesystem (`/api/v2/fs/*`)

    /// `GET /api/v2/fs/roots`
    func fsRoots(nodeIP: String? = nil, cwd: Bool = false) async throws -> [KoreFSRoot] {
        struct Response: Decodable { let roots: [KoreFSRoot]? }
        var items: [URLQueryItem] = []
        if let nodeIP, !nodeIP.isEmpty { items.append(URLQueryItem(name: "node_ip", value: nodeIP)) }
        if cwd { items.append(URLQueryItem(name: "cwd", value: "1")) }
        var path = "/api/v2/fs/roots"
        if !items.isEmpty {
            var comps = URLComponents()
            comps.queryItems = items
            if let q = comps.percentEncodedQuery { path += "?\(q)" }
        }
        let data = try await http.send(path: path)
        return try JSONDecoder().decode(Response.self, from: data).roots ?? []
    }

    /// `GET /api/v2/fs/list`
    func listDirectory(nodeIP: String? = nil, path: String, hidden: Bool = false, cwd: Bool = false) async throws -> KoreFSListing {
        var items: [URLQueryItem] = [URLQueryItem(name: "path", value: path)]
        if let nodeIP, !nodeIP.isEmpty { items.append(URLQueryItem(name: "node_ip", value: nodeIP)) }
        if hidden { items.append(URLQueryItem(name: "hidden", value: "1")) }
        if cwd { items.append(URLQueryItem(name: "cwd", value: "1")) }
        var comps = URLComponents()
        comps.queryItems = items
        let suffix = comps.percentEncodedQuery.map { "?\($0)" } ?? ""
        let data = try await http.send(path: "/api/v2/fs/list" + suffix)
        return try JSONDecoder().decode(KoreFSListing.self, from: data)
    }

    /// `GET /api/v2/fs/read`
    func readFile(nodeIP: String? = nil, path: String, tail: Int? = nil) async throws -> KoreFileContent {
        var items: [URLQueryItem] = [URLQueryItem(name: "path", value: path)]
        if let nodeIP, !nodeIP.isEmpty { items.append(URLQueryItem(name: "node_ip", value: nodeIP)) }
        if let tail { items.append(URLQueryItem(name: "tail", value: String(tail))) }
        var comps = URLComponents()
        comps.queryItems = items
        let suffix = comps.percentEncodedQuery.map { "?\($0)" } ?? ""
        let data = try await http.send(path: "/api/v2/fs/read" + suffix)
        return try JSONDecoder().decode(KoreFileContent.self, from: data)
    }

    /// `POST /api/v2/fs/upload` (UTF-8 text write via base64 payload)
    func writeFile(nodeIP: String? = nil, path: String, content: String) async throws {
        var payload: [String: KoreJSONValue] = [
            "path": .string(path),
            "data_b64": .string(Data(content.utf8).base64EncodedString()),
            "append": .bool(false),
            "offset": .number(0),
        ]
        if let nodeIP, !nodeIP.isEmpty { payload["node_ip"] = .string(nodeIP) }
        let body = try JSONEncoder().encode(KoreJSONValue.object(payload))
        _ = try await http.send(path: "/api/v2/fs/upload", method: "POST", body: body)
    }

    /// `POST /api/v2/fs/mkdir`
    func makeDirectory(nodeIP: String? = nil, path: String) async throws {
        var payload: [String: KoreJSONValue] = ["path": .string(path)]
        if let nodeIP, !nodeIP.isEmpty { payload["node_ip"] = .string(nodeIP) }
        let body = try JSONEncoder().encode(KoreJSONValue.object(payload))
        _ = try await http.send(path: "/api/v2/fs/mkdir", method: "POST", body: body)
    }

    /// `POST /api/v2/fs/delete`
    func deletePath(nodeIP: String? = nil, path: String) async throws {
        var payload: [String: KoreJSONValue] = ["path": .string(path)]
        if let nodeIP, !nodeIP.isEmpty { payload["node_ip"] = .string(nodeIP) }
        let body = try JSONEncoder().encode(KoreJSONValue.object(payload))
        _ = try await http.send(path: "/api/v2/fs/delete", method: "POST", body: body)
    }

    /// `POST /api/v2/fs/rename`
    func renamePath(nodeIP: String? = nil, path: String, destination: String) async throws {
        var payload: [String: KoreJSONValue] = ["path": .string(path), "dst": .string(destination)]
        if let nodeIP, !nodeIP.isEmpty { payload["node_ip"] = .string(nodeIP) }
        let body = try JSONEncoder().encode(KoreJSONValue.object(payload))
        _ = try await http.send(path: "/api/v2/fs/rename", method: "POST", body: body)
    }

    /// `GET /api/v2/fs/search`
    func searchDirectory(nodeIP: String? = nil, root: String, query: String, limit: Int = 30) async throws -> [KoreFSSearchItem] {
        struct Response: Decodable { let items: [KoreFSSearchItem]? }
        var items: [URLQueryItem] = [
            URLQueryItem(name: "root", value: root),
            URLQueryItem(name: "q", value: query),
            URLQueryItem(name: "limit", value: String(limit)),
        ]
        if let nodeIP, !nodeIP.isEmpty { items.append(URLQueryItem(name: "node_ip", value: nodeIP)) }
        var comps = URLComponents()
        comps.queryItems = items
        let suffix = comps.percentEncodedQuery.map { "?\($0)" } ?? ""
        let data = try await http.send(path: "/api/v2/fs/search" + suffix)
        return try JSONDecoder().decode(Response.self, from: data).items ?? []
    }

    // MARK: Notification & Daemon Config (`/api/v2/config`, `/api/v2/notify/*`)

    /// `GET /api/v2/config` -> extracts `config.notifications`
    func notifyConfig() async throws -> KoreNotifyConfig {
        struct ConfigWrapper: Decodable {
            struct Inner: Decodable { let notifications: KoreNotifyConfig? }
            let config: Inner?
        }
        let data = try await http.send(path: "/api/v2/config")
        return try JSONDecoder().decode(ConfigWrapper.self, from: data).config?.notifications ?? KoreNotifyConfig()
    }

    /// `POST /api/v2/config` -> patches `{"notifications": ...}`
    @discardableResult
    func updateNotifyConfig(_ config: KoreNotifyConfig) async throws -> KoreNotifyConfig {
        struct Patch: Encodable { let notifications: KoreNotifyConfig }
        struct ConfigWrapper: Decodable {
            struct Inner: Decodable { let notifications: KoreNotifyConfig? }
            let config: Inner?
        }
        let body = try JSONEncoder().encode(Patch(notifications: config))
        let data = try await http.send(path: "/api/v2/config", method: "POST", body: body)
        return try JSONDecoder().decode(ConfigWrapper.self, from: data).config?.notifications ?? config
    }

    /// `POST /api/v2/notify/test`
    @discardableResult
    func sendTestNotification(channelID: String? = nil, title: String? = nil, body: String? = nil) async throws -> Data {
        var payload: [String: KoreJSONValue] = [:]
        if let channelID { payload["channel_id"] = .string(channelID) }
        if let title { payload["title"] = .string(title) }
        if let body { payload["body"] = .string(body) }
        let encoded = try JSONEncoder().encode(KoreJSONValue.object(payload))
        return try await http.send(path: "/api/v2/notify/test", method: "POST", body: encoded)
    }

    // MARK: Client Identity & Server Status / Version

    /// `client.set_label` RPC
    func setClientLabel(_ label: String) async throws {
        try await call("client.set_label", ["label": .string(label)])
    }

    /// `server.status` RPC
    func serverStatus() async throws -> KoreServerStatus {
        try await call("server.status", [:], as: KoreServerStatus.self)
    }

    /// `server.version` RPC
    func serverVersion() async throws -> KoreServerVersion {
        try await call("server.version", [:], as: KoreServerVersion.self)
    }
}
