import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

public enum KorePairingError: Error, Equatable, LocalizedError {
    case invalidScheme
    case controlCharacters
    case missingParameter(String)
    case invalidParameter(name: String, reason: String)
    case noReachableAddress(String)
    case serverRejected(status: Int, message: String)
    case invalidResponse

    public var errorDescription: String? {
        switch self {
        case .invalidScheme: return "pairing URI must start with kore://pair?"
        case .controlCharacters: return "pairing URI contains control characters"
        case .missingParameter(let name): return "missing required pairing parameter: \(name)"
        case .invalidParameter(let name, let reason): return "invalid pairing parameter '\(name)': \(reason)"
        case .noReachableAddress(let detail): return "no reachable pairing endpoint succeeded: \(detail)"
        case .serverRejected(let status, let msg): return "pairing failed (HTTP \(status)): \(msg)"
        case .invalidResponse: return "invalid pairing claim response from server"
        }
    }
}

/// Rex-aligned `kore://pair?...` pairing URI parser and formatter.
public struct KorePairingURI: Sendable, Equatable {
    public let host: String?
    public let addrs: [String]
    public let code: String
    public let fp: String?
    public let name: String?
    public let transport: KoreTransportKind?
    public let exp: UInt64?

    public init(
        host: String? = nil,
        addrs: [String],
        code: String,
        fp: String? = nil,
        name: String? = nil,
        transport: KoreTransportKind? = nil,
        exp: UInt64? = nil
    ) {
        self.host = host
        self.addrs = addrs
        self.code = code
        self.fp = fp
        self.name = name
        self.transport = transport
        self.exp = exp
    }

    public init(parsing raw: String) throws {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) else {
            throw KorePairingError.controlCharacters
        }
        let rest: String
        if trimmed.hasPrefix("kore://pair?") {
            rest = String(trimmed.dropFirst("kore://pair?".count))
        } else if trimmed.hasPrefix("KORE://pair?") {
            rest = String(trimmed.dropFirst("KORE://pair?".count))
        } else {
            throw KorePairingError.invalidScheme
        }

        var host: String?
        var addrs: [String] = []
        var code: String?
        var fp: String?
        var name: String?
        var transport: KoreTransportKind?
        var exp: UInt64?

        for (k, rawVal) in KoreEndpointSpec.parseQueryPairs(rest) {
            let val = rawVal.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !val.isEmpty else { continue }
            switch k {
            case "host":
                guard val.count <= 96 else {
                    throw KorePairingError.invalidParameter(name: "host", reason: "exceeds 96 chars")
                }
                host = val
            case "addrs", "addr", "a":
                for part in val.split(separator: ",") {
                    let ep = String(part).trimmingCharacters(in: .whitespacesAndNewlines)
                    guard !ep.isEmpty else { continue }
                    let parsed: KoreEndpointSpec
                    do {
                        parsed = try KoreEndpointSpec.parseOrHostPort(ep)
                    } catch {
                        throw KorePairingError.invalidParameter(name: "addrs", reason: "invalid address '\(ep)'")
                    }
                    addrs.append(parsed.uriString)
                }
            case "code", "t":
                guard val.count >= 6, val.count <= 128, !val.contains(where: \.isWhitespace) else {
                    throw KorePairingError.invalidParameter(name: "code", reason: "must be 6..128 non-whitespace chars")
                }
                code = val
            case "fp", "tls_fingerprint":
                do {
                    fp = try KoreTLSPin(parsing: val).canonical
                } catch {
                    throw KorePairingError.invalidParameter(name: "fp", reason: error.localizedDescription)
                }
            case "name", "n":
                name = String(val.prefix(64))
            case "transport":
                guard let kind = KoreTransportKind(parsing: val) else {
                    throw KorePairingError.invalidParameter(name: "transport", reason: "unknown transport '\(val)'")
                }
                transport = kind
            case "exp":
                guard let ts = UInt64(val) else {
                    throw KorePairingError.invalidParameter(name: "exp", reason: "invalid epoch '\(val)'")
                }
                exp = ts
            default:
                break
            }
        }

        guard !addrs.isEmpty else { throw KorePairingError.missingParameter("addrs") }
        guard let code else { throw KorePairingError.missingParameter("code") }

        self.host = host
        self.addrs = addrs
        self.code = code
        self.fp = fp
        self.name = name
        self.transport = transport
        self.exp = exp
    }

    public var tlsPin: KoreTLSPin? {
        guard let fp else { return nil }
        return try? KoreTLSPin(parsing: fp)
    }

    public var uriString: String {
        var params: [String] = []
        if let host { params.append("host=\(KoreEndpointSpec.percentEncode(host))") }
        params.append("addrs=\(KoreEndpointSpec.percentEncode(addrs.joined(separator: ",")))")
        params.append("code=\(KoreEndpointSpec.percentEncode(code))")
        if let fp { params.append("fp=\(KoreEndpointSpec.percentEncode(fp))") }
        if let name { params.append("name=\(KoreEndpointSpec.percentEncode(name))") }
        if let transport { params.append("transport=\(transport.rawValue)") }
        if let exp { params.append("exp=\(exp)") }
        return "kore://pair?\(params.joined(separator: "&"))"
    }
}

public struct KorePairClaimRequest: Codable, Sendable, Equatable {
    public let code: String
    public let deviceName: String?
    public let clientKind: String?

    public init(code: String, deviceName: String? = nil, clientKind: String? = nil) {
        self.code = code
        self.deviceName = deviceName
        self.clientKind = clientKind
    }

    enum CodingKeys: String, CodingKey {
        case code
        case deviceName = "device_name"
        case clientKind = "client_kind"
    }
}

public struct KorePairClaimResponse: Codable, Sendable, Equatable {
    public let ok: Bool
    public let token: String
    public let tokenID: String
    public let scope: [String]
    public let hostID: String
    public let label: String
    public let endpoints: [String]
    public let tlsFingerprint: String?

    enum CodingKeys: String, CodingKey {
        case ok, token, scope, label, endpoints
        case tokenID = "token_id"
        case hostID = "host_id"
        case tlsFingerprint = "tls_fingerprint"
    }
}

public struct KorePairingClaimResult: Sendable, Equatable {
    public let profile: KoreHostProfile
    public let token: String
    public let tokenID: String
    public let matchedAddress: String
    public let scope: [String]
}

/// REST helper for claiming a `kore://pair?...` session over pinned HTTPS or HTTP.
public struct KorePairingClient: Sendable {
    public typealias RequestExecutor = @Sendable (URLRequest, KoreTLSPin?) async throws -> (Data, URLResponse)

    private let execute: RequestExecutor

    public init(execute: RequestExecutor? = nil) {
        self.execute = execute ?? Self.defaultExecutor
    }

    public static let defaultExecutor: RequestExecutor = { request, pin in
        let delegate = KoreTLSDelegate(pin: pin)
        let session = delegate.makeSession(configuration: .ephemeral)
        defer { session.finishTasksAndInvalidate() }
        return try await session.data(for: request)
    }

    /// Claim `uri` by attempting each HTTP(S) candidate address in `uri.addrs` in order,
    /// pinning `uri.tlsPin` automatically on HTTPS connections.
    public func claimPairing(
        uri: KorePairingURI,
        deviceName: String? = nil,
        clientKind: String = "macos",
        labelOverride: String? = nil
    ) async throws -> KorePairingClaimResult {
        let payload = try JSONEncoder().encode(
            KorePairClaimRequest(code: uri.code, deviceName: deviceName, clientKind: clientKind)
        )
        var lastError: Error?

        for rawAddr in uri.addrs {
            guard let spec = try? KoreEndpointSpec.parseOrHostPort(rawAddr),
                  case .http(let httpSpec) = spec,
                  let baseURL = httpSpec.baseURL else {
                continue
            }
            let effectivePin = httpSpec.tls ? (uri.tlsPin ?? httpSpec.tlsPin) : nil
            let endpoint = try KoreEndpoint(baseURL: baseURL, token: "", tlsPin: effectivePin)
            let request = try endpoint.request(path: "/api/v2/pair/claim", method: "POST", body: payload)

            do {
                let (data, response) = try await execute(request, effectivePin)
                guard let http = response as? HTTPURLResponse else {
                    throw KorePairingError.invalidResponse
                }
                guard (200..<300).contains(http.statusCode) else {
                    let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
                    let msg = obj?["error"] as? String ?? HTTPURLResponse.localizedString(forStatusCode: http.statusCode)
                    throw KorePairingError.serverRejected(status: http.statusCode, message: msg)
                }
                let claim = try JSONDecoder().decode(KorePairClaimResponse.self, from: data)
                guard claim.ok, !claim.token.isEmpty else {
                    throw KorePairingError.invalidResponse
                }
                let chosenLabel = [labelOverride, uri.name, claim.label, claim.hostID]
                    .compactMap { $0?.trimmingCharacters(in: .whitespacesAndNewlines) }
                    .first { !$0.isEmpty } ?? "Kore Host"
                let finalFP = claim.tlsFingerprint ?? effectivePin?.canonical
                var combinedEndpoints = claim.endpoints.isEmpty ? uri.addrs : claim.endpoints
                if !combinedEndpoints.contains(httpSpec.baseURLString) {
                    combinedEndpoints.insert(httpSpec.baseURLString, at: 0)
                }
                let profile = KoreHostProfile(
                    label: String(chosenLabel.prefix(64)),
                    endpoints: combinedEndpoints,
                    tlsFingerprint: finalFP,
                    hostID: claim.hostID,
                    preferredTransport: uri.transport ?? (httpSpec.tls ? .https : .http),
                    isDefault: false,
                    lastConnectedAt: Date()
                )
                return KorePairingClaimResult(
                    profile: profile,
                    token: claim.token,
                    tokenID: claim.tokenID,
                    matchedAddress: httpSpec.baseURLString,
                    scope: claim.scope
                )
            } catch let pairingErr as KorePairingError {
                // Definitive HTTP 4xx rejection from server (invalid/expired/rate-limited code) should not be masked.
                if case .serverRejected(let status, _) = pairingErr, (400..<500).contains(status) {
                    throw pairingErr
                }
                lastError = pairingErr
            } catch {
                lastError = error
            }
        }

        if let pairingErr = lastError as? KorePairingError {
            throw pairingErr
        }
        throw KorePairingError.noReachableAddress(lastError?.localizedDescription ?? "no HTTP(S) address in addrs")
    }
}
