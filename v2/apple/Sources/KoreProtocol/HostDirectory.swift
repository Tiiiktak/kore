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
    case pairing(KorePairingURI)

    public enum Problem: Error, Equatable, LocalizedError, Sendable {
        case empty
        case unsupported(String)
        case invalid(String)

        public var errorDescription: String? {
            switch self {
            case .empty: return "Enter an HTTP or HTTPS URL, an ssh:// address, a hostname and port, or a kore://pair link."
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
        if lower.hasPrefix("mosh://") {
            return .failure(.unsupported("The Mac app connects over HTTP, HTTPS or ssh://. Use ssh:// for this host."))
        }
        if lower.hasPrefix("unix://") || text.hasPrefix("/") || text.hasPrefix("~") {
            return .failure(.unsupported("The Mac app can't open a socket path. Use the daemon's HTTP address, or ssh:// with ?socket=."))
        }
        // `me@host` with no scheme is an SSH login, as in Rex.
        var candidate = text
        if !lower.contains("://"), text.contains("@") { candidate = "ssh://" + text }
        let spec: KoreEndpointSpec
        do {
            spec = try KoreEndpointSpec.parseOrHostPort(candidate)
        } catch KoreEndpointSpecError.unsupportedScheme {
            // A bare hostname with no port: assume Kore's default port.
            if !candidate.contains("://"), !candidate.contains(where: { $0 == "/" || $0 == " " }),
               let spec = try? KoreEndpointSpec.parseOrHostPort("\(candidate):\(KoreHostAddress.defaultPort)") {
                return classify(spec)
            }
            return .failure(.invalid("\(text) is not an HTTP, HTTPS or ssh:// address."))
        } catch {
            return .failure(.invalid(error.localizedDescription))
        }
        return classify(spec)
    }

    private static func classify(_ spec: KoreEndpointSpec) -> Result<KoreHostAddress, Problem> {
        switch spec {
        case .http(let http): return .success(.http(http))
        case .ssh(let ssh): return .success(.ssh(ssh))
        case .mosh: return .failure(.unsupported("The Mac app connects over HTTP, HTTPS or ssh://. Use ssh:// for this host."))
        case .unix: return .failure(.unsupported("The Mac app can't open a socket path. Use the daemon's HTTP address, or ssh:// with ?socket=."))
        }
    }

    /// The daemon's default TCP port (`kore daemon --bind`).
    public static let defaultPort: UInt16 = 8198

    /// The name Rex gives a new host: its hostname.
    public var suggestedName: String {
        switch self {
        case .http(let h): return h.host
        case .ssh(let s): return s.host
        case .pairing(let p): return p.name ?? p.host ?? "Kore Host"
        }
    }

    /// The endpoint string the store keeps.
    public var endpointString: String? {
        switch self {
        case .http(let h): return h.uriString
        case .ssh(let s): return s.uriString
        case .pairing: return nil
        }
    }

    public var isTLS: Bool {
        if case .http(let h) = self { return h.tls }
        return false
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
            case .ssh: return true
            case .pairing: return false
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
    /// An OpenSSH local forward first, then HTTP (or HTTPS when pinned) to it.
    case sshTunnel(KoreEndpointSpec.SshSpec, pin: KoreTLSPin?)
    case unsupported(String)

    public static func resolve(_ profile: KoreHostProfile) -> KoreHostRoute {
        guard let raw = profile.primaryEndpoint, let spec = try? KoreEndpointSpec.parseOrHostPort(raw) else {
            return .unsupported("This host has no address the Mac app can use.")
        }
        let pin = profile.tlsPin
        switch spec {
        case .http(let http):
            let plain = KoreEndpointSpec.HttpSpec(tls: http.tls, host: http.host, port: http.port, basePath: http.basePath)
            guard let url = plain.baseURL else { return .unsupported("Invalid address \(raw).") }
            return .direct(url: url, pin: http.tls ? (pin ?? http.tlsPin) : nil)
        case .ssh(let ssh):
            return .sshTunnel(ssh, pin: pin)
        case .mosh:
            return .unsupported("mosh:// hosts are not supported in the Mac app yet; use ssh://.")
        case .unix:
            return .unsupported("Socket paths are not supported in the Mac app.")
        }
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
