import Foundation

/// Preserves extension fields so newer daemon fields survive client decoding and re-encoding.
public enum KoreJSONValue: Codable, Equatable, Sendable {
    case null, bool(Bool), number(Double), string(String), array([KoreJSONValue]), object([String: KoreJSONValue])
    public init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if c.decodeNil() { self = .null }
        else if let v = try? c.decode(Bool.self) { self = .bool(v) }
        else if let v = try? c.decode(Double.self) { self = .number(v) }
        else if let v = try? c.decode(String.self) { self = .string(v) }
        else if let v = try? c.decode([KoreJSONValue].self) { self = .array(v) }
        else { self = .object(try c.decode([String: KoreJSONValue].self)) }
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .null: try c.encodeNil()
        case .bool(let value): try c.encode(value)
        case .number(let value): try c.encode(value)
        case .string(let value): try c.encode(value)
        case .array(let value): try c.encode(value)
        case .object(let value): try c.encode(value)
        }
    }
}

/// REST models follow the daemon's JSON rather than its separate protocol layout model.
public struct KoreHost: Codable, Equatable, Sendable {
    public let hostID: String, label: String, hostname: String, version: String
    public let online: Bool, blocks: Int, uptimeS: UInt64
    public var nodeID: String?
    public var v21HostID: String?
    public var selfIP: String?
    public var extensions: [String: KoreJSONValue] = [:]
    enum CodingKeys: String, CodingKey, CaseIterable {
        case hostID = "host_id", label, hostname, version, online, blocks, uptimeS = "uptime_s"
        case nodeID = "node_id", v21HostID = "v2_1_host_id", selfIP = "self_ip"
    }
    public init(hostID: String, label: String, hostname: String, version: String, online: Bool, blocks: Int, uptimeS: UInt64, nodeID: String? = nil, v21HostID: String? = nil, selfIP: String? = nil, extensions: [String: KoreJSONValue] = [:]) {
        self.hostID = hostID; self.label = label; self.hostname = hostname; self.version = version
        self.online = online; self.blocks = blocks; self.uptimeS = uptimeS
        self.nodeID = nodeID; self.v21HostID = v21HostID; self.selfIP = selfIP
        self.extensions = extensions
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        hostID = try c.decode(String.self, forKey: .hostID)
        label = try c.decode(String.self, forKey: .label)
        hostname = try c.decode(String.self, forKey: .hostname)
        version = try c.decode(String.self, forKey: .version)
        online = try c.decode(Bool.self, forKey: .online)
        blocks = try c.decode(Int.self, forKey: .blocks)
        uptimeS = try c.decode(UInt64.self, forKey: .uptimeS)
        nodeID = try c.decodeIfPresent(String.self, forKey: .nodeID)
        v21HostID = try c.decodeIfPresent(String.self, forKey: .v21HostID)
        selfIP = try c.decodeIfPresent(String.self, forKey: .selfIP)
        extensions = try KoreCoding.extensions(decoder, allowing: Set(CodingKeys.allCases.map(\.stringValue)))
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(hostID, forKey: .hostID)
        try c.encode(label, forKey: .label)
        try c.encode(hostname, forKey: .hostname)
        try c.encode(version, forKey: .version)
        try c.encode(online, forKey: .online)
        try c.encode(blocks, forKey: .blocks)
        try c.encode(uptimeS, forKey: .uptimeS)
        try c.encodeIfPresent(nodeID, forKey: .nodeID)
        try c.encodeIfPresent(v21HostID, forKey: .v21HostID)
        try c.encodeIfPresent(selfIP, forKey: .selfIP)
        try KoreCoding.encode(extensions, to: encoder, excluding: Set(CodingKeys.allCases.map(\.stringValue)))
    }
}
public struct KoreAgentBinding: Codable, Sendable {
    public let provider: String
    public let sessionID: String?, transcriptPath: String?, title: String?, firstPrompt: String?, activity: String?, fgProcess: String?, fgPID: UInt32?, bindingConfidence: String?
    enum CodingKeys: String, CodingKey { case provider, sessionID = "session_id", transcriptPath = "transcript_path", title, firstPrompt = "first_prompt", activity, fgProcess = "fg_process", fgPID = "fg_pid", bindingConfidence = "binding_confidence" }
}
public struct KoreBlock: Codable, Sendable {
    public let id: String, name: String, sessionID: String, hostID: String, cwd: String, title: String, status: String
    public let size: PaneSize
    public let seq: UInt64, createdAt: UInt64, updatedAt: UInt64
    public let customTitle: String?, titleSource: String?, fgProcess: String?
    public let pid: UInt32?, fgPID: UInt32?, exitCode: Int32?, ephemeral: Bool?, agent: KoreAgentBinding?
    public var extensions: [String: KoreJSONValue] = [:]
    enum CodingKeys: String, CodingKey, CaseIterable { case id, name, sessionID = "session_id", hostID = "host_id", cwd, title, status, size, seq, createdAt = "created_at", updatedAt = "updated_at", customTitle = "custom_title", titleSource = "title_source", fgProcess = "fg_process", pid, fgPID = "fg_pid", exitCode = "exit_code", ephemeral, agent }
    public init(from decoder: Decoder) throws { let c = try decoder.container(keyedBy: CodingKeys.self); id = try c.decode(String.self, forKey: .id); name = try c.decode(String.self, forKey: .name); sessionID = try c.decode(String.self, forKey: .sessionID); hostID = try c.decode(String.self, forKey: .hostID); cwd = try c.decode(String.self, forKey: .cwd); title = try c.decode(String.self, forKey: .title); status = try c.decode(String.self, forKey: .status); size = try c.decode(PaneSize.self, forKey: .size); seq = try c.decode(UInt64.self, forKey: .seq); createdAt = try c.decode(UInt64.self, forKey: .createdAt); updatedAt = try c.decode(UInt64.self, forKey: .updatedAt); customTitle = try c.decodeIfPresent(String.self, forKey: .customTitle); titleSource = try c.decodeIfPresent(String.self, forKey: .titleSource); fgProcess = try c.decodeIfPresent(String.self, forKey: .fgProcess); pid = try c.decodeIfPresent(UInt32.self, forKey: .pid); fgPID = try c.decodeIfPresent(UInt32.self, forKey: .fgPID); exitCode = try c.decodeIfPresent(Int32.self, forKey: .exitCode); ephemeral = try c.decodeIfPresent(Bool.self, forKey: .ephemeral); agent = try c.decodeIfPresent(KoreAgentBinding.self, forKey: .agent); extensions = try KoreCoding.extensions(decoder, allowing: Set(CodingKeys.allCases.map(\.stringValue))) }
    public func encode(to encoder: Encoder) throws { var c = encoder.container(keyedBy: CodingKeys.self); try c.encode(id, forKey: .id); try c.encode(name, forKey: .name); try c.encode(sessionID, forKey: .sessionID); try c.encode(hostID, forKey: .hostID); try c.encode(cwd, forKey: .cwd); try c.encode(title, forKey: .title); try c.encode(status, forKey: .status); try c.encode(size, forKey: .size); try c.encode(seq, forKey: .seq); try c.encode(createdAt, forKey: .createdAt); try c.encode(updatedAt, forKey: .updatedAt); try c.encodeIfPresent(customTitle, forKey: .customTitle); try c.encodeIfPresent(titleSource, forKey: .titleSource); try c.encodeIfPresent(fgProcess, forKey: .fgProcess); try c.encodeIfPresent(pid, forKey: .pid); try c.encodeIfPresent(fgPID, forKey: .fgPID); try c.encodeIfPresent(exitCode, forKey: .exitCode); try c.encodeIfPresent(ephemeral, forKey: .ephemeral); try c.encodeIfPresent(agent, forKey: .agent); try KoreCoding.encode(extensions, to: encoder, excluding: Set(CodingKeys.allCases.map(\.stringValue))) }
}
public indirect enum KoreLayoutNode: Codable, Equatable, Sendable {
    case leaf(blockID: String)
    case split(id: String, direction: String, ratio: Double, a: KoreLayoutNode, b: KoreLayoutNode)
    case unknown(type: String, fields: [String: KoreJSONValue])
    enum Keys: String, CodingKey { case type, blockID = "block_id", id, dir, ratio, a, b }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        switch try c.decode(String.self, forKey: .type) {
        case "leaf": self = .leaf(blockID: try c.decode(String.self, forKey: .blockID))
        case "split": self = .split(id: try c.decode(String.self, forKey: .id), direction: try c.decode(String.self, forKey: .dir), ratio: try c.decode(Double.self, forKey: .ratio), a: try c.decode(Self.self, forKey: .a), b: try c.decode(Self.self, forKey: .b))
        default:
            let fields = try decoder.singleValueContainer().decode([String: KoreJSONValue].self)
            self = .unknown(type: try c.decode(String.self, forKey: .type), fields: fields)
        }
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: Keys.self)
        switch self {
        case .leaf(let blockID): try c.encode("leaf", forKey: .type); try c.encode(blockID, forKey: .blockID)
        case .split(let id, let direction, let ratio, let a, let b): try c.encode("split", forKey: .type); try c.encode(id, forKey: .id); try c.encode(direction, forKey: .dir); try c.encode(ratio, forKey: .ratio); try c.encode(a, forKey: .a); try c.encode(b, forKey: .b)
        case .unknown(_, let fields): var single = encoder.singleValueContainer(); try single.encode(fields)
        }
    }
}
public struct KoreLayoutTree: Codable, Equatable, Sendable {
    public let revision: UInt64, root: KoreLayoutNode?, focusedBlock: String?, zoomedBlock: String?
    enum CodingKeys: String, CodingKey, CaseIterable { case revision, root, focusedBlock = "focused_block", zoomedBlock = "zoomed_block" }
    public init(from decoder: Decoder) throws { let c = try decoder.container(keyedBy: CodingKeys.self); revision = try c.decode(UInt64.self, forKey: .revision); root = try c.decodeIfPresent(KoreLayoutNode.self, forKey: .root); focusedBlock = try c.decodeIfPresent(String.self, forKey: .focusedBlock); zoomedBlock = try c.decodeIfPresent(String.self, forKey: .zoomedBlock) }
    public func encode(to encoder: Encoder) throws { var c = encoder.container(keyedBy: CodingKeys.self); try c.encode(revision, forKey: .revision); try c.encodeIfPresent(root, forKey: .root); try c.encodeIfPresent(focusedBlock, forKey: .focusedBlock); try c.encodeIfPresent(zoomedBlock, forKey: .zoomedBlock) }
}

public struct KoreUndoCloseEntry: Codable, Equatable, Sendable {
    public let undoID: String
    public let nodeIP: String
    public let name: String
    public let entityID: String
    public let label: String
    public let provider: String
    public let cwd: String
    public let closedAt: UInt64
    public let expiresAt: UInt64
    public let undoableForSecs: UInt64
    public var extensions: [String: KoreJSONValue] = [:]
    enum CodingKeys: String, CodingKey, CaseIterable {
        case undoID = "undo_id", nodeIP = "node_ip", name, label, provider, cwd
        case entityID = "entity_id", closedAt = "closed_at", expiresAt = "expires_at"
        case undoableForSecs = "undoable_for_secs"
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        undoID = try c.decode(String.self, forKey: .undoID)
        nodeIP = try c.decodeIfPresent(String.self, forKey: .nodeIP) ?? ""
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        entityID = try c.decodeIfPresent(String.self, forKey: .entityID) ?? ""
        label = try c.decodeIfPresent(String.self, forKey: .label) ?? ""
        provider = try c.decodeIfPresent(String.self, forKey: .provider) ?? ""
        cwd = try c.decodeIfPresent(String.self, forKey: .cwd) ?? ""
        closedAt = try c.decodeIfPresent(UInt64.self, forKey: .closedAt) ?? 0
        expiresAt = try c.decodeIfPresent(UInt64.self, forKey: .expiresAt) ?? 0
        undoableForSecs = try c.decodeIfPresent(UInt64.self, forKey: .undoableForSecs) ?? 0
        extensions = try KoreCoding.extensions(decoder, allowing: Set(CodingKeys.allCases.map(\.stringValue)))
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(undoID, forKey: .undoID)
        try c.encode(nodeIP, forKey: .nodeIP)
        try c.encode(name, forKey: .name)
        try c.encode(entityID, forKey: .entityID)
        try c.encode(label, forKey: .label)
        try c.encode(provider, forKey: .provider)
        try c.encode(cwd, forKey: .cwd)
        try c.encode(closedAt, forKey: .closedAt)
        try c.encode(expiresAt, forKey: .expiresAt)
        try c.encode(undoableForSecs, forKey: .undoableForSecs)
        try KoreCoding.encode(extensions, to: encoder, excluding: Set(CodingKeys.allCases.map(\.stringValue)))
    }
}

public struct KoreUndoCloseResult: Decodable, Sendable {
    public let entry: KoreUndoCloseEntry?
    public let block: KoreBlock?
    public let session: KoreBlock?
    enum CodingKeys: String, CodingKey { case entry, block, session }
}

public struct UiPromptRequest: Encodable, Sendable {
    public var id: String?
    public var title: String
    public var message: String
    public var kind: String
    public init(id: String? = nil, title: String, message: String, kind: String = "info") {
        self.id = id; self.title = title; self.message = message; self.kind = kind
    }
}

public struct OpenURLRequest: Encodable, Sendable {
    public var url: String
    public init(_ url: String) { self.url = url }
}

public struct KoreBlockInputRequest: Encodable, Sendable {
    public var name: String
    public var data: String?
    public var text: String?
    public var dataBase64: String?
    public var enter: Bool?
    public init(name: String, text: String, enter: Bool? = nil) {
        self.name = name; self.text = text; self.enter = enter
    }
    enum CodingKeys: String, CodingKey {
        case name, data, text, enter
        case dataBase64 = "data_b64"
    }
}

public struct KoreBlockCapture: Decodable, Sendable {
    public let output: String
    public let text: String
    public let lines: Int
    public let cols: Int
    public let rows: Int
    public let cursorX: Int
    public let cursorY: Int
    enum CodingKeys: String, CodingKey {
        case output, text, lines, cols, rows
        case cursorX = "cursor_x", cursorY = "cursor_y"
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        output = try c.decodeIfPresent(String.self, forKey: .output) ?? ""
        text = try c.decodeIfPresent(String.self, forKey: .text) ?? ""
        lines = try c.decodeIfPresent(Int.self, forKey: .lines) ?? 0
        cols = try c.decodeIfPresent(Int.self, forKey: .cols) ?? 0
        rows = try c.decodeIfPresent(Int.self, forKey: .rows) ?? 0
        cursorX = try c.decodeIfPresent(Int.self, forKey: .cursorX) ?? 0
        cursorY = try c.decodeIfPresent(Int.self, forKey: .cursorY) ?? 0
    }
}

public struct KoreFSItem: Codable, Equatable, Sendable {
    public let name: String
    public let kind: String
    public let size: UInt64
    public let mtime: UInt64
    public let target: String?
    public let broken: Bool

    public init(name: String, kind: String, size: UInt64 = 0, mtime: UInt64 = 0, target: String? = nil, broken: Bool = false) {
        self.name = name
        self.kind = kind
        self.size = size
        self.mtime = mtime
        self.target = target
        self.broken = broken
    }
}

public struct KoreFSListing: Codable, Equatable, Sendable {
    public let path: String
    public let entries: [KoreFSItem]
    public let truncated: Bool

    public init(path: String, entries: [KoreFSItem], truncated: Bool = false) {
        self.path = path
        self.entries = entries
        self.truncated = truncated
    }
}

public struct KoreFileContent: Codable, Equatable, Sendable {
    public let path: String
    public let content: String
    public let size: UInt64
    public let truncated: Bool
    public let binary: Bool?
    public let mtime: UInt64?

    public init(path: String, content: String, size: UInt64, truncated: Bool = false, binary: Bool? = false, mtime: UInt64? = nil) {
        self.path = path
        self.content = content
        self.size = size
        self.truncated = truncated
        self.binary = binary
        self.mtime = mtime
    }
}
public struct KoreCreateBlock: Encodable, Sendable {
    public var name: String?, cwd: String?, provider: String?, binary: String?, model: String?, resumeID: String?, permissionMode: String?, nodeIP: String?, clientRequestID: String?
    public var command: [String]?, extraArgs: [String]?, env: [String: String]?, ephemeral: Bool?, size: KoreCreateSize?
    public init(name: String? = nil, cwd: String? = nil) { self.name = name; self.cwd = cwd }
    enum CodingKeys: String, CodingKey { case name, cwd, provider, binary, model, resumeID = "resume_id", permissionMode = "permission_mode", nodeIP = "node_ip", clientRequestID = "client_request_id", command, extraArgs = "extra_args", env, ephemeral, size }
}
public struct KoreCreateSize: Encodable, Sendable {
    public var cols: UInt16, rows: UInt16, pixelW: UInt16, pixelH: UInt16
    public init(cols: UInt16, rows: UInt16, pixelW: UInt16 = 0, pixelH: UInt16 = 0) { self.cols = cols; self.rows = rows; self.pixelW = pixelW; self.pixelH = pixelH }
    enum CodingKeys: String, CodingKey { case cols, rows, pixelW = "pixel_w", pixelH = "pixel_h" }
}
public struct KoreSplitRequest: Encodable, Sendable {
    public var dir: String, ratio: Double?, blockID: String?, newBlockID: String?, nodeIP: String?, name: String?, cwd: String?
    public init(dir: String = "right", blockID: String? = nil, newBlockID: String? = nil, ratio: Double? = nil, nodeIP: String? = nil, name: String? = nil, cwd: String? = nil) { self.dir = dir; self.blockID = blockID; self.newBlockID = newBlockID; self.ratio = ratio; self.nodeIP = nodeIP; self.name = name; self.cwd = cwd }
    enum CodingKeys: String, CodingKey { case dir, ratio, blockID = "block_id", newBlockID = "new_block_id", nodeIP = "node_ip", name, cwd }
}
public struct KoreSplitResult: Decodable, Sendable { public let blockID: String, tree: KoreLayoutTree, createdBlock: KoreBlock?; enum CodingKeys: String, CodingKey { case blockID = "block_id", tree, createdBlock = "created_block" } }
public struct KoreFocusResult: Decodable, Sendable { public let focusedBlock: String, tree: KoreLayoutTree; enum CodingKeys: String, CodingKey { case focusedBlock = "focused_block", tree } }

public struct KoreZoomResult: Decodable, Sendable {
    public let zoomedBlock: String?
    public let tree: KoreLayoutTree
    enum CodingKeys: String, CodingKey { case zoomedBlock = "zoomed_block", tree }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        zoomedBlock = try c.decodeIfPresent(String.self, forKey: .zoomedBlock)
        tree = try c.decode(KoreLayoutTree.self, forKey: .tree)
    }
}

public struct KoreClientsSnapshot: Decodable, Sendable {
    public let clients: [KoreClientInfo]
    public let selfClientID: String?
    enum CodingKeys: String, CodingKey { case clients, selfClientID = "self_client_id" }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        clients = try c.decodeIfPresent([KoreClientInfo].self, forKey: .clients) ?? []
        selfClientID = try c.decodeIfPresent(String.self, forKey: .selfClientID)
    }
}

public struct KoreClientInfo: Codable, Equatable, Sendable {
    public let clientID: String
    public let kind: String
    public let label: String
    public let focusedBlockID: String?
    public let connectedAt: UInt64?
    public let lastSeenAt: UInt64?
    enum CodingKeys: String, CodingKey {
        case clientID = "client_id", kind, label
        case focusedBlockID = "focused_block_id"
        case connectedAt = "connected_at", lastSeenAt = "last_seen_at"
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        clientID = try c.decodeIfPresent(String.self, forKey: .clientID) ?? ""
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? ""
        label = try c.decodeIfPresent(String.self, forKey: .label) ?? ""
        focusedBlockID = try c.decodeIfPresent(String.self, forKey: .focusedBlockID)
        connectedAt = try c.decodeIfPresent(UInt64.self, forKey: .connectedAt)
        lastSeenAt = try c.decodeIfPresent(UInt64.self, forKey: .lastSeenAt)
    }
}
public struct KoreResources: Sendable {
    public let http: KoreHTTPClient
    public init(http: KoreHTTPClient) { self.http = http }
    public func host() async throws -> KoreHost {
        let resp = try JSONDecoder().decode(HostResponse.self, from: await http.send(path: "/api/v2/host"))
        var host = resp.host
        if host.nodeID == nil { host.nodeID = resp.nodeID }
        if host.v21HostID == nil { host.v21HostID = resp.v21HostID }
        if host.selfIP == nil { host.selfIP = resp.selfIP }
        return host
    }
    public func blocks(nodeIP: String? = nil) async throws -> [KoreBlock] {
        var components = URLComponents(); components.path = "/api/v2/blocks"
        if let nodeIP = nodeIP { components.queryItems = [URLQueryItem(name: "node_ip", value: nodeIP)] }
        return try JSONDecoder().decode(BlocksResponse.self, from: await http.send(path: components.string!)).blocks
    }
    public func layoutTree() async throws -> KoreLayoutTree { try JSONDecoder().decode(TreeResponse.self, from: await http.send(path: "/api/v2/layout/tree")).tree }
    public func createBlock(_ request: KoreCreateBlock) async throws -> KoreBlock { try JSONDecoder().decode(CreateResponse.self, from: await http.send(path: "/api/v2/blocks", method: "POST", body: JSONEncoder().encode(request))).block }
    public func deleteBlock(id: String) async throws { _ = try await http.send(path: "/api/v2/blocks/\(Self.escapePath(id))", method: "DELETE") }
    public func split(_ request: KoreSplitRequest) async throws -> KoreSplitResult { try JSONDecoder().decode(KoreSplitResult.self, from: await http.send(path: "/api/v2/layout/split", method: "POST", body: JSONEncoder().encode(request))) }
    public func focus(target: String) async throws -> KoreFocusResult { try JSONDecoder().decode(KoreFocusResult.self, from: await http.send(path: "/api/v2/layout/focus", method: "POST", body: JSONEncoder().encode(["target": target]))) }
    public func zoom(blockID: String? = nil) async throws -> KoreZoomResult { try JSONDecoder().decode(KoreZoomResult.self, from: await http.send(path: "/api/v2/layout/zoom", method: "POST", body: JSONEncoder().encode(ZoomRequest(blockID: blockID)))) }
    public func moveBlock(blockID: String, targetBlockID: String, dir: String = "right") async throws -> KoreLayoutTree {
        struct Body: Encodable { let blockID, targetBlockID, dir: String; enum CodingKeys: String, CodingKey { case blockID = "block_id", targetBlockID = "target_block_id", dir } }
        struct Response: Decodable { let tree: KoreLayoutTree }
        return try JSONDecoder().decode(Response.self, from: await http.send(path: "/api/v2/layout/move", method: "POST", body: JSONEncoder().encode(Body(blockID: blockID, targetBlockID: targetBlockID, dir: dir)))).tree
    }
    public func swapBlocks(_ a: String, _ b: String) async throws -> KoreLayoutTree {
        struct Body: Encodable { let blockA, blockB: String; enum CodingKeys: String, CodingKey { case blockA = "block_a", blockB = "block_b" } }
        struct Response: Decodable { let tree: KoreLayoutTree }
        return try JSONDecoder().decode(Response.self, from: await http.send(path: "/api/v2/layout/swap", method: "POST", body: JSONEncoder().encode(Body(blockA: a, blockB: b)))).tree
    }
    public func resizeLayout(blockID: String? = nil, dir: String? = nil, delta: Double? = nil, ratio: Double? = nil) async throws -> KoreLayoutTree {
        struct Body: Encodable {
            let blockID: String?
            let dir: String?
            let delta: Double?
            let ratio: Double?
            enum CodingKeys: String, CodingKey { case blockID = "block_id", dir, delta, ratio }
        }
        struct Response: Decodable { let tree: KoreLayoutTree }
        let body = Body(blockID: blockID, dir: dir, delta: delta, ratio: ratio)
        return try JSONDecoder().decode(Response.self, from: await http.send(path: "/api/v2/layout/resize", method: "POST", body: JSONEncoder().encode(body))).tree
    }
    public func clients() async throws -> KoreClientsSnapshot { try JSONDecoder().decode(KoreClientsSnapshot.self, from: await http.send(path: "/api/v2/clients")) }
    public func undoClose(action: String, name: String? = nil, undoID: String? = nil, undoableForSecs: UInt64? = nil) async throws -> KoreUndoCloseResult {
        var body: [String: Any] = ["action": action]
        if let name { body["name"] = name }
        if let undoID { body["undo_id"] = undoID }
        if let undoableForSecs { body["undoable_for_secs"] = undoableForSecs }
        return try JSONDecoder().decode(KoreUndoCloseResult.self, from: await http.send(path: "/api/v2/undo-close", method: "POST", body: JSONSerialization.data(withJSONObject: body)))
    }
    public func inputBlock(_ request: KoreBlockInputRequest) async throws { _ = try await http.send(path: "/api/v2/blocks/input", method: "POST", body: JSONEncoder().encode(request)) }
    public func sendInput(name: String, text: String, enter: Bool? = nil) async throws { try await inputBlock(KoreBlockInputRequest(name: name, text: text, enter: enter)) }
    public func sendKey(name: String, key: String, enter: Bool? = nil) async throws {
        try await inputBlock(KoreBlockInputRequest(name: name, text: key, enter: enter))
    }
    public func captureBlock(name: String, lines: Int = 200, ansi: Bool = true, screen: Bool = false) async throws -> KoreBlockCapture {
        var components = URLComponents()
        components.queryItems = [
            URLQueryItem(name: "name", value: name),
            URLQueryItem(name: "lines", value: String(lines)),
            URLQueryItem(name: "ansi", value: ansi ? "1" : "0"),
            URLQueryItem(name: "screen", value: screen ? "1" : "0"),
        ]
        let path = "/api/v2/blocks/capture?" + (components.percentEncodedQuery ?? "")
        return try JSONDecoder().decode(KoreBlockCapture.self, from: await http.send(path: path))
    }
    public func listDirectory(path: String? = nil, hidden: Bool = false, cwd: Bool = false) async throws -> KoreFSListing {
        var items: [URLQueryItem] = []
        if let path { items.append(URLQueryItem(name: "path", value: path)) }
        if hidden { items.append(URLQueryItem(name: "hidden", value: "1")) }
        if cwd { items.append(URLQueryItem(name: "cwd", value: "1")) }
        var components = URLComponents()
        components.queryItems = items
        let suffix = components.percentEncodedQuery.map { "?" + $0 } ?? ""
        return try JSONDecoder().decode(KoreFSListing.self, from: await http.send(path: "/api/v2/fs/list" + suffix))
    }
    public func readFile(path: String, tail: Int? = nil) async throws -> KoreFileContent {
        var components = URLComponents()
        components.queryItems = [URLQueryItem(name: "path", value: path)]
        if let tail { components.queryItems?.append(URLQueryItem(name: "tail", value: String(tail))) }
        let query = components.percentEncodedQuery ?? ""
        return try JSONDecoder().decode(KoreFileContent.self, from: await http.send(path: "/api/v2/fs/read?" + query))
    }
    public func uiPrompt(_ request: UiPromptRequest) async throws { _ = try await http.send(path: "/api/v2/ui-prompt", method: "POST", body: JSONEncoder().encode(request)) }
    public func openURL(_ request: OpenURLRequest) async throws { _ = try await http.send(path: "/api/v2/open-url", method: "POST", body: JSONEncoder().encode(request)) }

    private static func escapePath(_ value: String) -> String {
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove(charactersIn: "/")
        return value.addingPercentEncoding(withAllowedCharacters: allowed) ?? value
    }

    private struct ZoomRequest: Encodable { let blockID: String?; enum CodingKeys: String, CodingKey { case blockID = "block_id" } }
}
private struct KoreAnyKey: CodingKey {
    let stringValue: String
    let intValue: Int? = nil
    init?(stringValue: String) { self.stringValue = stringValue }
    init?(intValue: Int) { return nil }
}
private enum KoreCoding {
    static func extensions(_ decoder: Decoder, allowing known: Set<String>) throws -> [String: KoreJSONValue] {
        let c = try decoder.container(keyedBy: KoreAnyKey.self)
        var result: [String: KoreJSONValue] = [:]
        for key in c.allKeys where !known.contains(key.stringValue) { result[key.stringValue] = try c.decode(KoreJSONValue.self, forKey: key) }
        return result
    }
    static func encode(_ extras: [String: KoreJSONValue], to encoder: Encoder, excluding known: Set<String>) throws {
        var c = encoder.container(keyedBy: KoreAnyKey.self)
        for (key, value) in extras where !known.contains(key) { try c.encode(value, forKey: KoreAnyKey(stringValue: key)!) }
    }
}
private struct HostResponse: Decodable {
    let host: KoreHost
    let nodeID: String?
    let v21HostID: String?
    let selfIP: String?
    enum CodingKeys: String, CodingKey {
        case host
        case nodeID = "node_id"
        case v21HostID = "v2_1_host_id"
        case selfIP = "self_ip"
    }
}
private struct BlocksResponse: Decodable { let blocks: [KoreBlock] }
private struct TreeResponse: Decodable { let tree: KoreLayoutTree }
private struct CreateResponse: Decodable { let block: KoreBlock }


extension PaneSize: Encodable {
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(cols, forKey: .cols)
        try c.encode(rows, forKey: .rows)
        try c.encode(pixelW, forKey: .pixelW)
        try c.encode(pixelH, forKey: .pixelH)
    }
}
