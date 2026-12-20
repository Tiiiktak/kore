import Foundation

/// Supported Kore v2.1 multi-transport kinds (1:1 with `kore_proto::endpoint::TransportKind`).
public enum KoreTransportKind: String, Codable, Sendable, Equatable, CaseIterable {
    case unix
    case http
    case https
    case ssh
    case mosh
    case relay

    public init?(parsing raw: String) {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "unix", "uds": self = .unix
        case "http", "ws": self = .http
        case "https", "wss", "tls": self = .https
        case "ssh": self = .ssh
        case "mosh": self = .mosh
        case "relay", "relays": self = .relay
        default: return nil
        }
    }
}

public enum KoreEndpointSpecError: Error, Equatable, LocalizedError {
    case empty
    case controlCharacters
    case unsupportedScheme(String)
    case invalidAuthority(String)
    case invalidPort(String)
    case invalidUnixPath(String)
    case invalidQueryParameter(name: String, reason: String)
    case invalidFingerprint(String)
    case embeddedCredentials

    public var errorDescription: String? {
        switch self {
        case .empty: return "endpoint must not be empty"
        case .controlCharacters: return "endpoint contains control characters"
        case .unsupportedScheme(let s): return "unsupported transport scheme: \(s)"
        case .invalidAuthority(let msg): return "invalid endpoint authority: \(msg)"
        case .invalidPort(let p): return "invalid port: \(p)"
        case .invalidUnixPath(let msg): return "invalid unix socket path: \(msg)"
        case .invalidQueryParameter(let name, let reason): return "invalid query parameter '\(name)': \(reason)"
        case .invalidFingerprint(let msg): return "invalid TLS fingerprint: \(msg)"
        case .embeddedCredentials: return "embedded credentials are not allowed in HTTP(S) endpoints"
        }
    }
}

/// SHA-256 TLS pin matching either the leaf X.509 certificate DER (`sha256:<64hex>`)
/// or the leaf certificate's SubjectPublicKeyInfo DER (`spki-sha256:<64hex>`).
public enum KoreTLSPin: Sendable, Equatable, Hashable {
    case certSHA256(Data)
    case spkiSHA256(Data)

    public init(parsing raw: String) throws {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            throw KoreEndpointSpecError.invalidFingerprint("empty fingerprint")
        }
        let lower = trimmed.lowercased()
        let isSPKI: Bool
        let hexPart: String
        if lower.hasPrefix("spki-sha256:") {
            isSPKI = true
            hexPart = String(lower.dropFirst("spki-sha256:".count))
        } else if lower.hasPrefix("sha256:") {
            isSPKI = false
            hexPart = String(lower.dropFirst("sha256:".count))
        } else if lower.contains(":") && !Self.isColonHex(lower) {
            throw KoreEndpointSpecError.invalidFingerprint("unsupported pin prefix in '\(trimmed)'")
        } else {
            isSPKI = false
            hexPart = lower
        }

        let digest = try Self.decodeSHA256Hex(hexPart)
        self = isSPKI ? .spkiSHA256(digest) : .certSHA256(digest)
    }

    public var digest: Data {
        switch self {
        case .certSHA256(let data), .spkiSHA256(let data): return data
        }
    }

    public var canonical: String {
        switch self {
        case .certSHA256(let data): return "sha256:\(Self.encodeHexLower(data))"
        case .spkiSHA256(let data): return "spki-sha256:\(Self.encodeHexLower(data))"
        }
    }

    /// Constant-time comparison of two equal-length byte buffers.
    public static func constantTimeEqual(_ lhs: Data, _ rhs: Data) -> Bool {
        guard lhs.count == rhs.count, !lhs.isEmpty else { return false }
        var diff: UInt8 = 0
        for (a, b) in zip(lhs, rhs) {
            diff |= (a ^ b)
        }
        return diff == 0
    }

    public static func encodeHexLower(_ data: Data) -> String {
        let hex = Array("0123456789abcdef".utf8)
        var out = [UInt8]()
        out.reserveCapacity(data.count * 2)
        for byte in data {
            out.append(hex[Int(byte >> 4)])
            out.append(hex[Int(byte & 0x0F)])
        }
        return String(decoding: out, as: UTF8.self)
    }

    private static func isColonHex(_ s: String) -> Bool {
        let parts = s.split(separator: ":")
        guard parts.count == 32 else { return false }
        return parts.allSatisfy { $0.count == 2 && $0.utf8.allSatisfy(isHexDigit) }
    }

    private static func isHexDigit(_ b: UInt8) -> Bool {
        (b >= 0x30 && b <= 0x39) || (b >= 0x61 && b <= 0x66) || (b >= 0x41 && b <= 0x46)
    }

    private static func hexNibble(_ b: UInt8) -> UInt8? {
        switch b {
        case 0x30...0x39: return b - 0x30
        case 0x61...0x66: return b - 0x61 + 10
        case 0x41...0x46: return b - 0x41 + 10
        default: return nil
        }
    }

    private static func decodeSHA256Hex(_ raw: String) throws -> Data {
        let cleaned = raw.filter { $0 != ":" && $0 != "-" }
        let bytes = Array(cleaned.utf8)
        guard bytes.count == 64 else {
            throw KoreEndpointSpecError.invalidFingerprint("expected 64 hex chars (SHA-256), got \(bytes.count)")
        }
        var out = Data(capacity: 32)
        for i in 0..<32 {
            guard let hi = hexNibble(bytes[i * 2]), let lo = hexNibble(bytes[i * 2 + 1]) else {
                throw KoreEndpointSpecError.invalidFingerprint("non-hex character in fingerprint")
            }
            out.append((hi << 4) | lo)
        }
        return out
    }
}

/// Unified multi-transport endpoint specification (1:1 with Rust `kore_proto::endpoint::KoreEndpointSpec`).
public enum KoreEndpointSpec: Sendable, Equatable {
    public struct HttpSpec: Sendable, Equatable {
        public let tls: Bool
        public let host: String
        public let port: UInt16?
        public let basePath: String
        public let tlsPin: KoreTLSPin?

        public init(tls: Bool, host: String, port: UInt16? = nil, basePath: String = "", tlsPin: KoreTLSPin? = nil) {
            self.tls = tls
            self.host = host
            self.port = port
            self.basePath = basePath
            self.tlsPin = tlsPin
        }

        public var baseURLString: String {
            let scheme = tls ? "https" : "http"
            let formattedHost = KoreEndpointSpec.formatHostForURL(host)
            let authority = port.map { "\(formattedHost):\($0)" } ?? formattedHost
            return "\(scheme)://\(authority)\(basePath)"
        }

        public var baseURL: URL? {
            URL(string: baseURLString)
        }

        public var wsBaseURLString: String {
            let scheme = tls ? "wss" : "ws"
            let formattedHost = KoreEndpointSpec.formatHostForURL(host)
            let authority = port.map { "\(formattedHost):\($0)" } ?? formattedHost
            return "\(scheme)://\(authority)\(basePath)"
        }

        public var uriString: String {
            guard let pin = tlsPin else { return baseURLString }
            return "\(baseURLString)?fp=\(KoreEndpointSpec.percentEncode(pin.canonical))"
        }
    }

    public struct SshSpec: Sendable, Equatable {
        public let user: String?
        public let host: String
        public let sshPort: UInt16?
        public let remoteSocket: String?
        public let remotePort: UInt16?
        public let identity: String?

        public init(
            user: String? = nil,
            host: String,
            sshPort: UInt16? = nil,
            remoteSocket: String? = nil,
            remotePort: UInt16? = nil,
            identity: String? = nil
        ) {
            self.user = user
            self.host = host
            self.sshPort = sshPort
            self.remoteSocket = remoteSocket
            self.remotePort = remotePort
            self.identity = identity
        }

        public var targetSpec: String {
            if let user { return "\(user)@\(host)" }
            return host
        }

        public var uriString: String {
            var out = "ssh://"
            if let user { out += "\(user)@" }
            out += KoreEndpointSpec.formatHostForURL(host)
            if let sshPort { out += ":\(sshPort)" }
            var params: [String] = []
            if let remoteSocket { params.append("socket=\(KoreEndpointSpec.percentEncode(remoteSocket))") }
            if let remotePort { params.append("port=\(remotePort)") }
            if let identity { params.append("identity=\(KoreEndpointSpec.percentEncode(identity))") }
            if !params.isEmpty { out += "?" + params.joined(separator: "&") }
            return out
        }
    }

    public struct MoshSpec: Sendable, Equatable {
        public let user: String?
        public let host: String
        public let sshPort: UInt16?
        public let udpPort: String?
        public let identity: String?
        public let block: String?

        public init(
            user: String? = nil,
            host: String,
            sshPort: UInt16? = nil,
            udpPort: String? = nil,
            identity: String? = nil,
            block: String? = nil
        ) {
            self.user = user
            self.host = host
            self.sshPort = sshPort
            self.udpPort = udpPort
            self.identity = identity
            self.block = block
        }

        public var targetSpec: String {
            if let user { return "\(user)@\(host)" }
            return host
        }

        public var uriString: String {
            var out = "mosh://"
            if let user { out += "\(user)@" }
            out += KoreEndpointSpec.formatHostForURL(host)
            if let sshPort { out += ":\(sshPort)" }
            var params: [String] = []
            if let udpPort { params.append("udp_port=\(KoreEndpointSpec.percentEncode(udpPort))") }
            if let identity { params.append("identity=\(KoreEndpointSpec.percentEncode(identity))") }
            if let block { params.append("block=\(KoreEndpointSpec.percentEncode(block))") }
            if !params.isEmpty { out += "?" + params.joined(separator: "&") }
            return out
        }
    }

    public struct RelaySpec: Sendable, Equatable {
        public let tls: Bool
        public let host: String
        public let port: UInt16?
        public let hostID: String
        public let basePath: String
        public let tlsPin: KoreTLSPin?

        public init(
            tls: Bool = true,
            host: String,
            port: UInt16? = nil,
            hostID: String,
            basePath: String = "",
            tlsPin: KoreTLSPin? = nil
        ) {
            self.tls = tls
            self.host = host
            self.port = port
            self.hostID = hostID
            self.basePath = basePath
            self.tlsPin = tlsPin
        }

        public var baseURLString: String {
            let scheme = tls ? "https" : "http"
            let formattedHost = KoreEndpointSpec.formatHostForURL(host)
            let authority = port.map { "\(formattedHost):\($0)" } ?? formattedHost
            return "\(scheme)://\(authority)\(basePath)"
        }

        public var baseURL: URL? {
            URL(string: baseURLString)
        }

        public var restPathPrefix: String {
            "/api/relay/\(KoreEndpointSpec.percentEncode(hostID))"
        }

        public var wsPath: String {
            "/ws/client/\(KoreEndpointSpec.percentEncode(hostID))"
        }

        public var uriString: String {
            let scheme = tls ? "relay" : "relay"
            let formattedHost = KoreEndpointSpec.formatHostForURL(host)
            let authority = port.map { "\(formattedHost):\($0)" } ?? formattedHost
            var out = "\(scheme)://\(authority)\(basePath)/\(KoreEndpointSpec.percentEncode(hostID))"
            var params: [String] = []
            if !tls { params.append("tls=false") }
            if let pin = tlsPin { params.append("fp=\(KoreEndpointSpec.percentEncode(pin.canonical))") }
            if !params.isEmpty { out += "?" + params.joined(separator: "&") }
            return out
        }
    }

    case unix(path: String)
    case http(HttpSpec)
    case ssh(SshSpec)
    case mosh(MoshSpec)
    case relay(RelaySpec)

    public var transportKind: KoreTransportKind {
        switch self {
        case .unix: return .unix
        case .http(let h): return h.tls ? .https : .http
        case .ssh: return .ssh
        case .mosh: return .mosh
        case .relay: return .relay
        }
    }

    public var tlsPin: KoreTLSPin? {
        switch self {
        case .http(let h): return h.tlsPin
        case .relay(let r): return r.tlsPin
        default: return nil
        }
    }

    public var uriString: String {
        switch self {
        case .unix(let path): return "unix://\(path)"
        case .http(let h): return h.uriString
        case .ssh(let s): return s.uriString
        case .mosh(let m): return m.uriString
        case .relay(let r): return r.uriString
        }
    }

    public init(parsing raw: String) throws {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { throw KoreEndpointSpecError.empty }
        guard !trimmed.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) else {
            throw KoreEndpointSpecError.controlCharacters
        }
        guard let range = trimmed.range(of: "://") else {
            throw KoreEndpointSpecError.unsupportedScheme(trimmed)
        }
        let scheme = trimmed[..<range.lowerBound].lowercased()
        let rest = String(trimmed[range.upperBound...])
        switch scheme {
        case "unix":
            self = try Self.parseUnix(rest)
        case "http", "ws":
            self = try Self.parseHttp(rest, tls: false)
        case "https", "wss":
            self = try Self.parseHttp(rest, tls: true)
        case "ssh":
            self = try Self.parseSsh(rest)
        case "mosh":
            self = try Self.parseMosh(rest)
        case "relay", "relays":
            self = try Self.parseRelay(rest, defaultTLS: true)
        default:
            throw KoreEndpointSpecError.unsupportedScheme(scheme)
        }
    }

    public static func parseOrHostPort(_ raw: String) throws -> KoreEndpointSpec {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { throw KoreEndpointSpecError.empty }
        if trimmed.contains("://") {
            return try KoreEndpointSpec(parsing: trimmed)
        }
        if trimmed.hasPrefix("/") {
            return try KoreEndpointSpec(parsing: "unix://\(trimmed)")
        }
        if let colon = trimmed.lastIndex(of: ":") {
            let hostPart = trimmed[..<colon]
            let portPart = trimmed[trimmed.index(after: colon)...]
            if !hostPart.isEmpty, !portPart.isEmpty, portPart.allSatisfy(\.isASCII), portPart.allSatisfy(\.isNumber) {
                return try KoreEndpointSpec(parsing: "http://\(trimmed)")
            }
        }
        throw KoreEndpointSpecError.unsupportedScheme(trimmed)
    }

    private static func parseUnix(_ rest: String) throws -> KoreEndpointSpec {
        let path = rest.split(whereSeparator: { $0 == "?" || $0 == "#" }).first.map(String.init) ?? ""
        guard path.hasPrefix("/"), path.count >= 2, !path.contains("\0") else {
            throw KoreEndpointSpecError.invalidUnixPath("unix:// requires an absolute socket path")
        }
        return .unix(path: path)
    }

    private static func parseHttp(_ rest: String, tls: Bool) throws -> KoreEndpointSpec {
        guard !rest.contains("#") else {
            throw KoreEndpointSpecError.invalidAuthority("fragments are not allowed")
        }
        let (beforeQuery, query) = splitOnce(rest, on: "?")
        let (authority, pathPart): (String, String)
        if let slash = beforeQuery.firstIndex(of: "/") {
            authority = String(beforeQuery[..<slash])
            pathPart = String(beforeQuery[slash...])
        } else {
            authority = beforeQuery
            pathPart = ""
        }
        if authority.contains("@") {
            throw KoreEndpointSpecError.embeddedCredentials
        }
        let (host, port) = try parseHostAndOptionalPort(authority)
        var basePath = pathPart
        while basePath.hasSuffix("/") { basePath.removeLast() }

        var pin: KoreTLSPin?
        if let query {
            for (k, v) in parseQueryPairs(query) {
                switch k {
                case "fp", "tls_fingerprint":
                    pin = try KoreTLSPin(parsing: v)
                default:
                    throw KoreEndpointSpecError.invalidQueryParameter(
                        name: k,
                        reason: "unexpected query parameter on HTTP(S) endpoint"
                    )
                }
            }
        }
        if pin != nil && !tls {
            throw KoreEndpointSpecError.invalidQueryParameter(
                name: "fp",
                reason: "TLS fingerprint pinning requires https:// or wss://"
            )
        }
        return .http(HttpSpec(tls: tls, host: host, port: port, basePath: basePath, tlsPin: pin))
    }

    private static func parseSsh(_ rest: String) throws -> KoreEndpointSpec {
        guard !rest.contains("#") else {
            throw KoreEndpointSpecError.invalidAuthority("fragments are not allowed")
        }
        let (beforeQuery, query) = splitOnce(rest, on: "?")
        let authority: String
        var remoteSocket: String?
        if let slash = beforeQuery.firstIndex(of: "/") {
            authority = String(beforeQuery[..<slash])
            let p = String(beforeQuery[slash...])
            if p.count > 1 { remoteSocket = p }
        } else {
            authority = beforeQuery
        }

        let (user, host, sshPort) = try parseUserHostPort(authority)
        var remotePort: UInt16?
        var identity: String?

        if let query {
            for (k, v) in parseQueryPairs(query) {
                switch k {
                case "socket":
                    guard v.hasPrefix("/"), v.count >= 2 else {
                        throw KoreEndpointSpecError.invalidQueryParameter(name: "socket", reason: "must be absolute path")
                    }
                    remoteSocket = v
                case "port":
                    remotePort = try parseNonZeroPort(v)
                case "identity":
                    guard !v.isEmpty, !v.hasPrefix("-") else {
                        throw KoreEndpointSpecError.invalidQueryParameter(name: "identity", reason: "invalid identity path")
                    }
                    identity = v
                default:
                    throw KoreEndpointSpecError.invalidQueryParameter(name: k, reason: "unknown ssh query parameter")
                }
            }
        }
        if remoteSocket != nil && remotePort != nil {
            throw KoreEndpointSpecError.invalidQueryParameter(
                name: "socket/port",
                reason: "specify either socket or port, not both"
            )
        }
        return .ssh(SshSpec(
            user: user,
            host: host,
            sshPort: sshPort,
            remoteSocket: remoteSocket,
            remotePort: remotePort,
            identity: identity
        ))
    }

    private static func parseMosh(_ rest: String) throws -> KoreEndpointSpec {
        guard !rest.contains("#") else {
            throw KoreEndpointSpecError.invalidAuthority("fragments are not allowed")
        }
        let (beforeQuery, query) = splitOnce(rest, on: "?")
        var authority = beforeQuery
        while authority.hasSuffix("/") { authority.removeLast() }
        guard !authority.contains("/") else {
            throw KoreEndpointSpecError.invalidAuthority("mosh:// does not accept a URL path (use ?block=...)")
        }
        let (user, host, authPort) = try parseUserHostPort(authority)
        var sshPort = authPort
        var udpPort: String?
        var identity: String?
        var block: String?

        if let query {
            for (k, v) in parseQueryPairs(query) {
                switch k {
                case "ssh_port":
                    sshPort = try parseNonZeroPort(v)
                case "udp_port":
                    try validateUDPPortSpec(v)
                    udpPort = v
                case "identity":
                    guard !v.isEmpty, !v.hasPrefix("-") else {
                        throw KoreEndpointSpecError.invalidQueryParameter(name: "identity", reason: "invalid identity path")
                    }
                    identity = v
                case "block":
                    guard !v.isEmpty, !v.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) else {
                        throw KoreEndpointSpecError.invalidQueryParameter(name: "block", reason: "invalid block identifier")
                    }
                    block = v
                default:
                    throw KoreEndpointSpecError.invalidQueryParameter(name: k, reason: "unknown mosh query parameter")
                }
            }
        }
        return .mosh(MoshSpec(
            user: user,
            host: host,
            sshPort: sshPort,
            udpPort: udpPort,
            identity: identity,
            block: block
        ))
    }

    private static func parseRelay(_ rest: String, defaultTLS: Bool) throws -> KoreEndpointSpec {
        guard !rest.contains("#") else {
            throw KoreEndpointSpecError.invalidAuthority("fragments are not allowed")
        }
        let (beforeQuery, query) = splitOnce(rest, on: "?")
        let (authority, pathPart): (String, String)
        if let slash = beforeQuery.firstIndex(of: "/") {
            authority = String(beforeQuery[..<slash])
            pathPart = String(beforeQuery[slash...])
        } else {
            authority = beforeQuery
            pathPart = ""
        }
        if authority.contains("@") {
            throw KoreEndpointSpecError.embeddedCredentials
        }
        let (host, port) = try parseHostAndOptionalPort(authority)

        var tls = defaultTLS
        var pin: KoreTLSPin?
        var queryHostID: String?
        if let query {
            for (k, v) in parseQueryPairs(query) {
                switch k {
                case "fp", "tls_fingerprint":
                    pin = try KoreTLSPin(parsing: v)
                case "host_id", "host":
                    guard !v.isEmpty else {
                        throw KoreEndpointSpecError.invalidQueryParameter(name: k, reason: "host_id must not be empty")
                    }
                    queryHostID = v
                case "tls":
                    switch v.lowercased() {
                    case "1", "true", "yes": tls = true
                    case "0", "false", "no": tls = false
                    default:
                        throw KoreEndpointSpecError.invalidQueryParameter(name: "tls", reason: "expected true or false")
                    }
                case "insecure":
                    if v == "1" || v.lowercased() == "true" { tls = false }
                default:
                    throw KoreEndpointSpecError.invalidQueryParameter(
                        name: k,
                        reason: "unexpected query parameter on relay:// endpoint"
                    )
                }
            }
        }
        if pin != nil && !tls {
            throw KoreEndpointSpecError.invalidQueryParameter(
                name: "fp",
                reason: "TLS fingerprint pinning requires TLS-enabled relay://"
            )
        }

        let segments = pathPart.split(separator: "/").map(String.init)
        let hostID: String
        let basePath: String
        if let qid = queryHostID {
            hostID = qid
            basePath = segments.isEmpty ? "" : "/" + segments.joined(separator: "/")
        } else if let last = segments.last, !last.isEmpty {
            hostID = last.removingPercentEncoding ?? last
            let prefixSegments = segments.dropLast()
            basePath = prefixSegments.isEmpty ? "" : "/" + prefixSegments.joined(separator: "/")
        } else {
            throw KoreEndpointSpecError.invalidAuthority("relay:// requires a target host_id path segment (e.g. relay://relay.example.com/host-1)")
        }

        return .relay(RelaySpec(
            tls: tls,
            host: host,
            port: port,
            hostID: hostID,
            basePath: basePath,
            tlsPin: pin
        ))
    }

    private static func validateUDPPortSpec(_ spec: String) throws {
        let (a, b) = splitOnce(spec, on: ":")
        if let b {
            let start = try parseNonZeroPort(a)
            let end = try parseNonZeroPort(b)
            guard start <= end else {
                throw KoreEndpointSpecError.invalidQueryParameter(name: "udp_port", reason: "start port > end port")
            }
        } else {
            _ = try parseNonZeroPort(a)
        }
    }

    private static func parseUserHostPort(_ authority: String) throws -> (String?, String, UInt16?) {
        guard !authority.isEmpty else { throw KoreEndpointSpecError.invalidAuthority("empty authority") }
        let user: String?
        let hostPort: String
        if let at = authority.lastIndex(of: "@") {
            let rawUser = String(authority[..<at])
            guard !rawUser.isEmpty, !rawUser.hasPrefix("-"), !rawUser.contains(":"),
                  !rawUser.contains(where: \.isWhitespace) else {
                throw KoreEndpointSpecError.invalidAuthority("invalid SSH user '\(rawUser)'")
            }
            user = rawUser.removingPercentEncoding ?? rawUser
            hostPort = String(authority[authority.index(after: at)...])
        } else {
            user = nil
            hostPort = authority
        }
        let (host, port) = try parseHostAndOptionalPort(hostPort)
        guard !host.hasPrefix("-") else {
            throw KoreEndpointSpecError.invalidAuthority("hostname must not start with '-'")
        }
        return (user, host, port)
    }

    private static func parseHostAndOptionalPort(_ authority: String) throws -> (String, UInt16?) {
        guard !authority.isEmpty else { throw KoreEndpointSpecError.invalidAuthority("missing host") }
        if authority.hasPrefix("[") {
            guard let close = authority.firstIndex(of: "]") else {
                throw KoreEndpointSpecError.invalidAuthority("unclosed IPv6 bracket")
            }
            let host = String(authority[authority.index(after: authority.startIndex)..<close])
            guard !host.isEmpty, !host.contains(where: \.isWhitespace) else {
                throw KoreEndpointSpecError.invalidAuthority("invalid IPv6 host")
            }
            let rest = String(authority[authority.index(after: close)...])
            if rest.isEmpty { return (host, nil) }
            guard rest.hasPrefix(":") else {
                throw KoreEndpointSpecError.invalidAuthority("unexpected trailing characters '\(rest)'")
            }
            return (host, try parseNonZeroPort(String(rest.dropFirst())))
        }
        guard !authority.contains(where: \.isWhitespace) else {
            throw KoreEndpointSpecError.invalidAuthority("whitespace in host")
        }
        if let colon = authority.lastIndex(of: ":") {
            let h = String(authority[..<colon])
            let p = String(authority[authority.index(after: colon)...])
            guard !h.contains(":") else {
                throw KoreEndpointSpecError.invalidAuthority("IPv6 address must be enclosed in [...]")
            }
            guard !h.isEmpty else { throw KoreEndpointSpecError.invalidAuthority("missing host before port") }
            return (h, try parseNonZeroPort(p))
        }
        return (authority, nil)
    }

    private static func parseNonZeroPort(_ raw: String) throws -> UInt16 {
        guard let p = UInt16(raw), p > 0 else {
            throw KoreEndpointSpecError.invalidPort(raw)
        }
        return p
    }

    static func splitOnce(_ s: String, on ch: Character) -> (String, String?) {
        guard let idx = s.firstIndex(of: ch) else { return (s, nil) }
        return (String(s[..<idx]), String(s[s.index(after: idx)...]))
    }

    static func parseQueryPairs(_ query: String) -> [(String, String)] {
        query.split(separator: "&").map { seg in
            let s = String(seg)
            let (k, v) = splitOnce(s, on: "=")
            let dk = k.replacingOccurrences(of: "+", with: " ").removingPercentEncoding ?? k
            let dv = (v ?? "").replacingOccurrences(of: "+", with: " ").removingPercentEncoding ?? (v ?? "")
            return (dk, dv)
        }
    }

    static func formatHostForURL(_ host: String) -> String {
        if host.contains(":") && !host.hasPrefix("[") { return "[\(host)]" }
        return host
    }

    static func percentEncode(_ input: String) -> String {
        let allowed = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.~")
        return input.addingPercentEncoding(withAllowedCharacters: allowed) ?? input
    }
}
