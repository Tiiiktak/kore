import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
#if canImport(Security)
import Security
#endif

/// What a person typed into Add Remote Host, classified.
///
/// Rex accepts "an HTTP or HTTPS URL, an ssh:// address, a bare hostname
/// and port, or an absolute socket path". Kore also accepts `ws(s)://`
/// (the same daemon, as Kore's CLI prints it) and `kore://pair` links.
/// Socket paths and `mosh://` are refused here: the Mac app reaches a
/// daemon over HTTP, directly or through an SSH tunnel.
public enum KoreHostAddress: Equatable, Sendable {
    case http(KoreEndpointSpec.HttpSpec)
    case ssh(KoreEndpointSpec.SshSpec)
    case relay(KoreEndpointSpec.RelaySpec)
    case unix(path: String)
    case mosh(KoreEndpointSpec.MoshSpec)
    case pairing(KorePairingURI)

    public enum Problem: Error, Equatable, LocalizedError, Sendable {
        case empty
        case unsupported(String)
        case invalid(String)

        public var errorDescription: String? {
            switch self {
            case .empty: return "Enter an HTTP/HTTPS URL, ssh://, relay://, mosh://, unix:// socket path, hostname:port, or kore://pair link."
            case .unsupported(let reason): return reason
            case .invalid(let reason): return reason
            }
        }
    }

    public static func classify(_ raw: String) -> Result<KoreHostAddress, Problem> {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return .failure(.empty) }
        let lower = text.lowercased()
        if lower.hasPrefix("kore://") {
            do { return .success(.pairing(try KorePairingURI(parsing: text))) } catch {
                return .failure(.invalid(error.localizedDescription))
            }
        }
        if text.hasPrefix("~") {
            let expanded = (text as NSString).expandingTildeInPath
            return classify("unix://\(expanded)")
        }
        // `me@host` with no scheme is an SSH login, as in Rex.
        var candidate = text
        if !lower.contains("://"), !text.hasPrefix("/"), text.contains("@") { candidate = "ssh://" + text }
        let spec: KoreEndpointSpec
        do {
            spec = try KoreEndpointSpec.parseOrHostPort(candidate)
        } catch KoreEndpointSpecError.unsupportedScheme {
            // A bare hostname with no port: assume Kore's default port.
            if !candidate.contains("://"), !candidate.contains(where: { $0 == "/" || $0 == " " }),
               let spec = try? KoreEndpointSpec.parseOrHostPort("\(candidate):\(KoreHostAddress.defaultPort)") {
                return classify(spec)
            }
            return .failure(.invalid("\(text) is not a valid HTTP, HTTPS, relay://, ssh://, mosh://, or unix:// address."))
        } catch {
            return .failure(.invalid(error.localizedDescription))
        }
        return classify(spec)
    }

    private static func classify(_ spec: KoreEndpointSpec) -> Result<KoreHostAddress, Problem> {
        switch spec {
        case .http(let http): return .success(.http(http))
        case .ssh(let ssh): return .success(.ssh(ssh))
        case .relay(let relay): return .success(.relay(relay))
        case .mosh(let mosh):
            #if os(macOS)
            return .success(.mosh(mosh))
            #else
            _ = mosh
            return .failure(.unsupported("mosh:// hosts require the Mac app. On iOS, use https:// or relay://."))
            #endif
        case .unix(let path):
            #if os(macOS)
            return .success(.unix(path: path))
            #else
            _ = path
            return .failure(.unsupported("unix:// socket paths require the Mac app. On iOS, use https:// or relay://."))
            #endif
        }
    }

    /// The daemon's default TCP port (`kore daemon --bind`).
    public static let defaultPort: UInt16 = 8198

    /// The name Rex gives a new host: its hostname.
    public var suggestedName: String {
        switch self {
        case .http(let h): return h.host
        case .ssh(let s): return s.host
        case .relay(let r): return r.hostID
        case .unix(let p): return URL(fileURLWithPath: p).deletingPathExtension().lastPathComponent
        case .mosh(let m): return m.host
        case .pairing(let p): return p.name ?? p.host ?? "Kore Host"
        }
    }

    /// The endpoint string the store keeps.
    public var endpointString: String? {
        switch self {
        case .http(let h): return h.uriString
        case .ssh(let s): return s.uriString
        case .relay(let r): return r.uriString
        case .unix(let p): return "unix://\(p)"
        case .mosh(let m): return m.uriString
        case .pairing: return nil
        }
    }

    public var isTLS: Bool {
        switch self {
        case .http(let h): return h.tls
        case .relay(let r): return r.tls
        default: return false
        }
    }
}

/// The Add/Edit Remote Host form, independent of any view.
public struct KoreHostDraft: Equatable, Sendable {
    public enum Credential: String, CaseIterable, Sendable { case token, pairingCode }

    public var address = ""
    public var name = ""
    public var token = ""
    public var fingerprint = ""
    public var pairingCode = ""
    public var credential: Credential = .token
    /// The host being edited; nil adds a new one.
    public var editingID: String?
    /// Editing keeps the saved token when the field is left empty.
    public var hasSavedToken = false

    public init(address: String = "", editingID: String? = nil) {
        self.address = address
        self.editingID = editingID
    }

    public init(editing profile: KoreHostProfile, hasSavedToken: Bool) {
        address = profile.primaryEndpoint ?? ""
        name = profile.label
        fingerprint = profile.tlsFingerprint ?? ""
        editingID = profile.id
        self.hasSavedToken = hasSavedToken
    }

    public var classified: Result<KoreHostAddress, KoreHostAddress.Problem> { KoreHostAddress.classify(address) }

    public var isPairingLink: Bool {
        if case .success(.pairing) = classified { return true }
        return false
    }

    /// A pairing code needs an HTTP(S) address to redeem it at.
    public var canUsePairingCode: Bool {
        if case .success(.http) = classified { return editingID == nil }
        return false
    }

    public var showsFingerprint: Bool {
        if case .success(let address) = classified {
            switch address {
            case .http(let h): return h.tls
            case .relay(let r): return r.tls
            case .ssh, .mosh: return true
            case .unix, .pairing: return false
            }
        }
        return false
    }

    /// What saving the form does.
    public enum Outcome: Equatable, Sendable {
        /// Store `profile`; `token` nil keeps the saved one, empty deletes it.
        case save(KoreHostProfile, token: String?)
        /// Redeem a pairing link or code, then store what it returns.
        case pair(KorePairingURI, label: String?)
    }

    public func outcome(existing: [KoreHostProfile] = [], now: Date = Date()) -> Result<Outcome, KoreHostAddress.Problem> {
        let address: KoreHostAddress
        switch classified {
        case .success(let a): address = a
        case .failure(let problem): return .failure(problem)
        }
        let typedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        if case .pairing(let uri) = address {
            return .success(.pair(uri, label: typedName.isEmpty ? nil : typedName))
        }
        let trimmedFP = fingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        var pin: KoreTLSPin?
        if !trimmedFP.isEmpty {
            guard showsFingerprint else {
                return .failure(.invalid("A TLS fingerprint needs an https:// or wss:// address."))
            }
            do { pin = try KoreTLSPin(parsing: trimmedFP) } catch {
                return .failure(.invalid("The fingerprint must be 64 hex digits, optionally after sha256: or spki-sha256:."))
            }
        }
        if credential == .pairingCode, editingID == nil {
            guard case .http(let http) = address else {
                return .failure(.invalid("Pairing codes are redeemed over an HTTP or HTTPS address."))
            }
            let code = pairingCode.trimmingCharacters(in: .whitespacesAndNewlines)
            guard code.count >= 6, code.count <= 128, !code.contains(where: \.isWhitespace) else {
                return .failure(.invalid("Enter the pairing code that `kore pair` printed."))
            }
            let plain = KoreEndpointSpec.HttpSpec(tls: http.tls, host: http.host, port: http.port, basePath: http.basePath)
            let uri = KorePairingURI(addrs: [plain.baseURLString], code: code, fp: (pin ?? http.tlsPin)?.canonical)
            return .success(.pair(uri, label: typedName.isEmpty ? nil : typedName))
        }
        guard let endpoint = address.endpointString else { return .failure(.invalid("Unsupported address.")) }
        let base = existing.first { $0.id == editingID }
        let others = existing.filter { $0.id != editingID }
        // An untyped name is the hostname, numbered when another host has it.
        let label = typedName.isEmpty
            ? (base?.label ?? KoreHostDirectory.uniqueLabel(address.suggestedName, existing: others))
            : typedName
        if others.contains(where: { $0.label.caseInsensitiveCompare(label) == .orderedSame }) {
            return .failure(.invalid("Another host is already named “\(label)”."))
        }
        if base == nil, others.contains(where: { KoreHostDirectory.sameEndpoint($0, endpoint) }) {
            return .failure(.invalid("That remote host is already saved."))
        }
        // A pin typed into the URL (`?fp=`) and one in the field must agree.
        if let pin, let urlPin = (try? KoreEndpointSpec.parseOrHostPort(endpoint))?.tlsPin, pin != urlPin {
            return .failure(.invalid("The fingerprint in the URL and the Fingerprint field differ."))
        }
        let profile = KoreHostProfile(
            id: base?.id ?? "host:\(UUID().uuidString.lowercased())",
            label: label,
            endpoints: [endpoint] + (base?.endpoints.dropFirst().filter { $0 != endpoint } ?? []),
            tlsFingerprint: pin?.canonical ?? (try? KoreEndpointSpec.parseOrHostPort(endpoint))?.tlsPin?.canonical,
            hostID: base?.hostID,
            preferredTransport: nil,
            isDefault: base?.isDefault ?? false,
            lastConnectedAt: base?.lastConnectedAt,
            createdAt: base?.createdAt ?? now,
            updatedAt: now
        )
        let typedToken = token.trimmingCharacters(in: .whitespacesAndNewlines)
        // Editing with an empty token field keeps the saved token.
        let tokenChange: String? = (editingID != nil && typedToken.isEmpty) ? nil : typedToken
        return .success(.save(profile, token: tokenChange))
    }
}

/// How the app reaches a saved host.
public enum KoreHostRoute: Equatable, Sendable {
    /// HTTP(S) straight to `url`, pinning `pin` when set.
    case direct(url: URL, pin: KoreTLSPin?)
    /// Relay endpoint (`/api/relay/{host_id}/...` + `/ws/client/{host_id}`).
    case relay(KoreEndpointSpec.RelaySpec, pin: KoreTLSPin?)
    /// An OpenSSH local forward first, then HTTP (or HTTPS when pinned) to it.
    case sshTunnel(KoreEndpointSpec.SshSpec, pin: KoreTLSPin?)
    /// Local Unix domain socket bridged over loopback (macOS).
    case unixSocket(path: String)
    /// Mosh roaming transport with SSH control-plane tunnel (macOS).
    case mosh(KoreEndpointSpec.MoshSpec, pin: KoreTLSPin?)
    case unsupported(String)

    public static func resolve(_ profile: KoreHostProfile) -> KoreHostRoute {
        prioritizedRoutes(for: profile).first ?? .unsupported("This host has no address the app can use.")
    }

    /// Resolves a single `KoreEndpointSpec` into a `KoreHostRoute`.
    public static func resolve(spec: KoreEndpointSpec, profilePin: KoreTLSPin?) -> KoreHostRoute {
        switch spec {
        case .http(let http):
            let plain = KoreEndpointSpec.HttpSpec(tls: http.tls, host: http.host, port: http.port, basePath: http.basePath)
            guard let url = plain.baseURL else { return .unsupported("Invalid address \(http.uriString).") }
            return .direct(url: url, pin: http.tls ? (profilePin ?? http.tlsPin) : nil)
        case .relay(let relay):
            guard relay.baseURL != nil else { return .unsupported("Invalid relay address \(relay.uriString).") }
            return .relay(relay, pin: relay.tls ? (profilePin ?? relay.tlsPin) : nil)
        case .ssh(let ssh):
            return .sshTunnel(ssh, pin: profilePin)
        case .unix(let path):
            #if os(macOS)
            return .unixSocket(path: path)
            #else
            _ = path
            return .unsupported("Socket paths require the Mac app.")
            #endif
        case .mosh(let mosh):
            #if os(macOS)
            return .mosh(mosh, pin: profilePin)
            #else
            _ = mosh
            return .unsupported("mosh:// hosts require the Mac app.")
            #endif
        }
    }

    /// Returns all saved endpoints sorted in multi-endpoint failover priority order:
    /// 1. Explicit `profile.preferredTransport` (if set)
    /// 2. LAN / direct `http://` & local `unix://`
    /// 3. Direct `https://`
    /// 4. `ssh://`
    /// 5. `mosh://`
    /// 6. `relay://`
    public static func prioritizedRoutes(for profile: KoreHostProfile) -> [KoreHostRoute] {
        let pin = profile.tlsPin
        let parsed: [(index: Int, spec: KoreEndpointSpec)] = profile.endpoints.enumerated().compactMap { idx, raw in
            guard let spec = try? KoreEndpointSpec.parseOrHostPort(raw) else { return nil }
            return (idx, spec)
        }
        guard !parsed.isEmpty else {
            return [.unsupported("This host has no valid address the app can use.")]
        }
        let sorted = parsed.sorted { lhs, rhs in
            let pL = transportPriority(lhs.spec, preferred: profile.preferredTransport)
            let pR = transportPriority(rhs.spec, preferred: profile.preferredTransport)
            if pL != pR { return pL < pR }
            return lhs.index < rhs.index
        }
        return sorted.map { resolve(spec: $0.spec, profilePin: pin) }
    }

    private static func transportPriority(_ spec: KoreEndpointSpec, preferred: KoreTransportKind?) -> Int {
        if let preferred, spec.transportKind == preferred { return -1 }
        switch spec {
        case .unix: return 0
        case .http(let h):
            if !h.tls { return isLocalOrLANHost(h.host) ? 1 : 2 }
            return isLocalOrLANHost(h.host) ? 2 : 3
        case .ssh: return 4
        case .mosh: return 5
        case .relay: return 6
        }
    }

    private static func isLocalOrLANHost(_ host: String) -> Bool {
        let h = host.lowercased()
        return h == "localhost" || h == "127.0.0.1" || h == "::1"
            || h.hasSuffix(".local") || h.hasPrefix("10.") || h.hasPrefix("192.168.")
            || h.hasPrefix("100.")
    }
}

/// Pure helpers for the host list the sidebar and the switcher show.
public enum KoreHostDirectory {
    /// The order hosts are listed in: the connected one first, then by name.
    public static func ordered(_ hosts: [KoreHostProfile], active: String?) -> [KoreHostProfile] {
        hosts.sorted { lhs, rhs in
            if (lhs.id == active) != (rhs.id == active) { return lhs.id == active }
            return lhs.label.localizedCaseInsensitiveCompare(rhs.label) == .orderedAscending
        }
    }

    /// The host to connect to at launch: the one used most recently.
    public static func launchHost(_ hosts: [KoreHostProfile]) -> KoreHostProfile? {
        hosts.filter { $0.lastConnectedAt != nil }.max { ($0.lastConnectedAt ?? .distantPast) < ($1.lastConnectedAt ?? .distantPast) }
            ?? hosts.first { $0.isDefault }
    }

    /// Whether the sidebar lists hosts. Rex shows no host header for a
    /// single host; Kore shows them with two saved hosts, or one saved host
    /// that isn't the connection, so a click can switch to it.
    public static func showsHostHeaders(savedCount: Int, activeIsSaved: Bool, connected: Bool) -> Bool {
        savedCount >= 2 || (savedCount == 1 && (!connected || !activeIsSaved))
    }

    /// The saved host that already reaches what `raw` names, if any.
    public static func match(_ raw: String, in hosts: [KoreHostProfile]) -> KoreHostProfile? {
        guard case .success(let address) = KoreHostAddress.classify(raw), let endpoint = address.endpointString else { return nil }
        return hosts.first { sameEndpoint($0, endpoint) }
    }

    /// `label`, or `label 2`, `label 3`... when another host has it.
    public static func uniqueLabel(_ label: String, existing: [KoreHostProfile], excluding id: String? = nil) -> String {
        let base = String(label.trimmingCharacters(in: .whitespacesAndNewlines).prefix(60))
        let taken = Set(existing.filter { $0.id != id }.map { $0.label.lowercased() })
        let start = base.isEmpty ? "Kore Host" : base
        guard taken.contains(start.lowercased()) else { return start }
        var n = 2
        while taken.contains("\(start) \(n)".lowercased()) { n += 1 }
        return "\(start) \(n)"
    }

    /// Whether `profile` already reaches `endpoint` (same scheme, host, port, path).
    public static func sameEndpoint(_ profile: KoreHostProfile, _ endpoint: String) -> Bool {
        guard let target = try? KoreEndpointSpec.parseOrHostPort(endpoint) else { return false }
        return profile.endpoints.contains { raw in
            guard let spec = try? KoreEndpointSpec.parseOrHostPort(raw) else { return false }
            return key(spec) == key(target)
        }
    }

    private static func key(_ spec: KoreEndpointSpec) -> String {
        switch spec {
        case .http(let h):
            return "\(h.tls ? "https" : "http")://\(h.host.lowercased()):\(h.port ?? (h.tls ? 443 : 80))\(h.basePath)"
        case .relay(let r):
            return "relay://\(r.host.lowercased()):\(r.port ?? (r.tls ? 443 : 80))\(r.basePath)/\(r.hostID.lowercased())"
        case .ssh(let s):
            return "ssh://\(s.user ?? "")@\(s.host.lowercased()):\(s.sshPort ?? 22)/\(s.remoteSocket ?? "")\(s.remotePort.map(String.init) ?? "")"
        case .mosh(let m): return "mosh://\(m.user ?? "")@\(m.host.lowercased())"
        case .unix(let p): return "unix://\(p)"
        }
    }
}

public extension KoreTLSPin {
    /// The digest as colon-separated uppercase byte pairs, in two lines of
    /// 16, for a trust prompt people compare against the server's output.
    var displayLines: [String] {
        let pairs = Array(KoreTLSPin.encodeHexLower(digest).uppercased()).chunked(2).map { String($0) }
        return pairs.chunked(16).map { $0.joined(separator: ":") }
    }

    var algorithmLabel: String {
        switch self {
        case .certSHA256: return "SHA-256 (certificate)"
        case .spkiSHA256: return "SHA-256 (public key)"
        }
    }
}

private extension Array {
    func chunked(_ size: Int) -> [[Element]] {
        stride(from: 0, to: count, by: size).map { Array(self[$0..<Swift.min($0 + size, count)]) }
    }
}

/// The URL session delegate of an app connection: never follows redirects
/// (the token must not reach another server), enforces a TLS pin when one
/// is set, and otherwise trusts what the system trusts. It records the
/// SHA-256 of a certificate it refuses, so the app can show it in a trust
/// prompt (first use) or a changed-certificate warning.
public final class KoreConnectionSessionDelegate: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    public let pin: KoreTLSPin?
    private let lock = NSLock()
    private var captured: KoreTLSPin?

    public init(pin: KoreTLSPin?) {
        self.pin = pin
        super.init()
    }

    /// The SHA-256 of a leaf certificate this delegate refused: one the
    /// system doesn't trust (no pin set), or one that doesn't match the pin.
    public var refusedCertificate: KoreTLSPin? {
        lock.lock(); defer { lock.unlock() }
        return captured
    }

    public func urlSession(_ session: URLSession, task: URLSessionTask,
                           willPerformHTTPRedirection response: HTTPURLResponse,
                           newRequest request: URLRequest,
                           completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }

    public func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
                           completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        let (disposition, credential) = evaluate(challenge)
        completionHandler(disposition, credential)
    }

    public func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
                           completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        let (disposition, credential) = evaluate(challenge)
        completionHandler(disposition, credential)
    }

    #if canImport(Security)
    private func capture(_ trust: SecTrust) {
        guard let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate], let leaf = chain.first else { return }
        let der = SecCertificateCopyData(leaf) as Data
        lock.lock()
        captured = .certSHA256(KoreTLSVerifier.certificateSHA256(der: der))
        lock.unlock()
    }
    #endif

    private func evaluate(_ challenge: URLAuthenticationChallenge) -> (URLSession.AuthChallengeDisposition, URLCredential?) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              let trust = challenge.protectionSpace.serverTrust else {
            return (.performDefaultHandling, nil)
        }
        #if canImport(Security)
        if let pin {
            if KoreTLSVerifier.matches(trust: trust, pin: pin) {
                return (.useCredential, URLCredential(trust: trust))
            }
            capture(trust)
            return (.cancelAuthenticationChallenge, nil)
        }
        if SecTrustEvaluateWithError(trust, nil) {
            return (.useCredential, URLCredential(trust: trust))
        }
        capture(trust)
        return (.cancelAuthenticationChallenge, nil)
        #else
        return (.performDefaultHandling, nil)
        #endif
    }
}
