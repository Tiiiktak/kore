import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// An authenticated connection to a Kore daemon. Tokens stay in headers.
public struct KoreEndpoint: Sendable {
    public let baseURL: URL
    public let tlsPin: KoreTLSPin?
    public let relayHostID: String?
    private let token: String

    public enum EndpointError: Error, Equatable {
        case invalidURL
    }

    public init(baseURL: URL, token: String, tlsPin: KoreTLSPin? = nil, relayHostID: String? = nil) throws {
        guard let scheme = baseURL.scheme?.lowercased(), ["http", "https"].contains(scheme),
              baseURL.host != nil, baseURL.user == nil, baseURL.password == nil,
              baseURL.query == nil, baseURL.fragment == nil else {
            throw EndpointError.invalidURL
        }
        if tlsPin != nil && scheme != "https" {
            throw EndpointError.invalidURL
        }
        self.baseURL = baseURL
        self.tlsPin = tlsPin
        self.relayHostID = relayHostID?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false ? relayHostID : nil
        self.token = token.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    public init(spec: KoreEndpointSpec, token: String) throws {
        switch spec {
        case .http(let http):
            guard let url = http.baseURL else { throw EndpointError.invalidURL }
            try self.init(baseURL: url, token: token, tlsPin: http.tlsPin, relayHostID: nil)
        case .relay(let relay):
            guard let url = relay.baseURL else { throw EndpointError.invalidURL }
            try self.init(baseURL: url, token: token, tlsPin: relay.tlsPin, relayHostID: relay.hostID)
        default:
            throw EndpointError.invalidURL
        }
    }

    /// Build a `URLSession` honoring `tlsPin` when present, or `.shared` otherwise.
    public func makeURLSession(configuration: URLSessionConfiguration = .ephemeral) -> URLSession {
        guard let tlsPin else { return .shared }
        return KoreTLSDelegate(pin: tlsPin).makeSession(configuration: configuration)
    }

    /// Paths are appended beneath any base path, so reverse proxy prefixes remain intact.
    /// For `relay://` endpoints, REST paths are rewritten under `/api/relay/{host_id}/...`.
    public func request(path: String, method: String = "GET", body: Data? = nil) throws -> URLRequest {
        let effectivePath: String
        if let relayHostID, !path.hasPrefix("/ws/client/") {
            let encodedID = KoreEndpointSpec.percentEncode(relayHostID)
            if path.hasPrefix("/api/relay/") {
                effectivePath = path
            } else if path.hasPrefix("/api/") {
                effectivePath = "/api/relay/\(encodedID)/" + String(path.dropFirst("/api/".count))
            } else if path == "/api" {
                effectivePath = "/api/relay/\(encodedID)"
            } else {
                effectivePath = "/api/relay/\(encodedID)" + path
            }
        } else {
            effectivePath = path
        }
        guard effectivePath.hasPrefix("/"), !effectivePath.hasPrefix("//"),
              var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false),
              let relative = URLComponents(string: effectivePath), relative.scheme == nil,
              relative.host == nil, relative.fragment == nil else {
            throw EndpointError.invalidURL
        }
        let prefix = components.percentEncodedPath.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        components.percentEncodedPath = (prefix.isEmpty ? "" : "/" + prefix) + relative.percentEncodedPath
        components.percentEncodedQuery = relative.percentEncodedQuery
        guard let url = components.url else { throw EndpointError.invalidURL }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.httpBody = body
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if body != nil { request.setValue("application/json", forHTTPHeaderField: "Content-Type") }
        if !token.isEmpty { request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        return request
    }

    public func webSocketRequest() throws -> URLRequest {
        let wsPath: String
        if let relayHostID {
            wsPath = "/ws/client/\(KoreEndpointSpec.percentEncode(relayHostID))"
        } else {
            wsPath = "/ws"
        }
        var request = try request(path: wsPath)
        guard let url = request.url, var parts = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
            throw EndpointError.invalidURL
        }
        parts.scheme = parts.scheme == "https" ? "wss" : "ws"
        guard let wsURL = parts.url else { throw EndpointError.invalidURL }
        request.url = wsURL
        return request
    }
}

public enum KoreAPIError: Error {
    case invalidResponse
    case server(status: Int, message: String)
    case rejected(message: String)
}

/// Stateless REST transport. A failed request never exposes the authorization header in its error.
public struct KoreHTTPClient: Sendable {
    public let endpoint: KoreEndpoint
    private let session: URLSession

    public init(endpoint: KoreEndpoint, session: URLSession = .shared) {
        self.endpoint = endpoint
        self.session = session
    }

    public func send(path: String, method: String = "GET", body: Data? = nil) async throws -> Data {
        let request = try endpoint.request(path: path, method: method, body: body)
        let (data, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse else { throw KoreAPIError.invalidResponse }
        let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
        // v2.0 sends `error` as a string, v2.1 as `{code, message, status}`.
        let detail = object?["error"] as? [String: Any]
        let message = object?["error"] as? String
            ?? detail.map { [$0["code"] as? String, $0["message"] as? String].compactMap { $0 }.joined(separator: ": ") }
            ?? HTTPURLResponse.localizedString(forStatusCode: http.statusCode)
        guard (200..<300).contains(http.statusCode) else {
            throw KoreAPIError.server(status: http.statusCode, message: message)
        }
        if object?["ok"] as? Bool == false { throw KoreAPIError.rejected(message: message) }
        return data
    }
}
