import Foundation
import KoreProtocol
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

/// A server TLS certificate or SSH host key the system doesn't yet trust,
/// shown in "Trust This Host?".
struct KoreTrustPrompt: Identifiable, Equatable {
    enum Kind: Equatable {
        case tlsCertificate(KoreTLSPin)
        case sshHostKey(KoreSSHHostKeyChallenge)
    }

    let id = UUID()
    let hostID: String
    let hostName: String
    let address: String
    let kind: Kind

    init(hostID: String, hostName: String, address: String, pin: KoreTLSPin) {
        self.hostID = hostID
        self.hostName = hostName
        self.address = address
        self.kind = .tlsCertificate(pin)
    }

    init(hostID: String, hostName: String, address: String, sshChallenge: KoreSSHHostKeyChallenge) {
        self.hostID = hostID
        self.hostName = hostName
        self.address = address
        self.kind = .sshHostKey(sshChallenge)
    }

    var algorithmLabel: String {
        switch kind {
        case .tlsCertificate(let pin): return pin.algorithmLabel
        case .sshHostKey(let challenge): return "SSH \(challenge.keyType) (SHA-256)"
        }
    }

    var displayLines: [String] {
        switch kind {
        case .tlsCertificate(let pin): return pin.displayLines
        case .sshHostKey(let challenge): return [challenge.fingerprint]
        }
    }

    var copyableFingerprint: String {
        switch kind {
        case .tlsCertificate(let pin): return pin.canonical
        case .sshHostKey(let challenge): return challenge.fingerprint
        }
    }

    var detailDescription: String {
        switch kind {
        case .tlsCertificate:
            return "\(hostName) presented a certificate this device doesn't trust. Compare its fingerprint with the server's before you connect."
        case .sshHostKey(let challenge):
            return "\(hostName) (\(challenge.host):\(challenge.port)) presented an unrecognized SSH host key. Verify its fingerprint before adding it to ~/.ssh/known_hosts."
        }
    }
}

/// Saved hosts: adding, pairing, editing, removing and switching. On macOS,
/// profiles and tokens live in a local `0600` JSON file inside
/// `~/Library/Application Support/Kore/hosts.json` (never macOS Keychain).
extension WorkspaceModel {
    func reloadHosts() { hosts = hostStore.list() }

    var activeHost: KoreHostProfile? { hosts.first { $0.id == activeHostID } }

    func host(id: String) -> KoreHostProfile? { hosts.first { $0.id == id } }

    func hasSavedToken(_ id: String) -> Bool { ((try? hostStore.token(forHostID: id)) ?? nil)?.isEmpty == false }

    func closeTunnel() {
        #if os(macOS)
        sshTunnel?.stop()
        sshTunnel = nil
        unixBridge?.stop()
        unixBridge = nil
        moshTransport?.stop()
        moshTransport = nil
        #endif
    }

    /// Connects to saved host `id`, attempting every saved endpoint in failover
    /// priority order (LAN/Unix → HTTPS → SSH → Mosh → Relay).
    func connect(toHost id: String) async {
        guard let profile = hostStore.host(id: id) else { return }
        // Keep previously active host available in the pool if desired, while tearing down active stream.
        tearDownConnection()
        closeTunnel()
        activeHostID = nil
        connectingHostID = id
        hostErrors[id] = nil
        error = nil
        relayHostID = nil
        Self.autoConnectUsed = true

        let savedToken: String
        do { savedToken = try hostStore.token(forHostID: id) ?? "" } catch {
            fail(id, "Couldn’t read the saved host token: \(error.localizedDescription)"); return
        }

        let routes = KoreHostRoute.prioritizedRoutes(for: profile)
        var lastFailure: String?

        for route in routes {
            guard connectingHostID == id else { return }
            closeTunnel()
            relayHostID = nil

            switch route {
            case .unsupported(let reason):
                lastFailure = reason
                continue

            case .direct(let url, let pin):
                address = url.absoluteString
                tlsPin = pin

            case .relay(let spec, let pin):
                guard let baseURL = spec.baseURL else {
                    lastFailure = "Invalid relay address \(spec.uriString)."
                    continue
                }
                address = baseURL.absoluteString
                tlsPin = pin
                relayHostID = spec.hostID

            case .sshTunnel(let spec, let pin):
                #if os(macOS)
                let tunnel = KoreSSHTunnel(spec: spec)
                sshTunnel = tunnel
                do {
                    let local = try await tunnel.start(timeout: 15, scheme: pin == nil ? "http" : "https")
                    guard connectingHostID == id else { tunnel.stop(); return }
                    address = local.absoluteString
                    tlsPin = pin
                } catch KoreSSHTunnelError.unknownHostKey(let challenge) {
                    guard connectingHostID == id else { return }
                    closeTunnel()
                    connectingHostID = nil
                    let reason = "Unknown SSH host key for \(challenge.host)."
                    hostErrors[id] = reason
                    trustPrompt = KoreTrustPrompt(
                        hostID: id,
                        hostName: profile.label,
                        address: spec.uriString,
                        sshChallenge: challenge
                    )
                    return
                } catch {
                    guard connectingHostID == id else { return }
                    closeTunnel()
                    lastFailure = "Couldn’t open the SSH tunnel to \(spec.host): \(error.localizedDescription)"
                    continue
                }
                #else
                _ = (spec, pin)
                lastFailure = "ssh:// hosts need the Mac app."
                continue
                #endif

            case .unixSocket(let path):
                #if os(macOS)
                let bridge = KoreUnixSocketBridge(socketPath: path)
                unixBridge = bridge
                do {
                    let local = try bridge.start()
                    guard connectingHostID == id else { bridge.stop(); return }
                    address = local.absoluteString
                    tlsPin = nil
                } catch {
                    closeTunnel()
                    lastFailure = error.localizedDescription
                    continue
                }
                #else
                _ = path
                lastFailure = "unix:// sockets need the Mac app."
                continue
                #endif

            case .mosh(let spec, let pin):
                #if os(macOS)
                let mosh = KoreMoshTransport(spec: spec)
                moshTransport = mosh
                do {
                    let local = try await mosh.startControlPlane(timeout: 15, scheme: pin == nil ? "http" : "https")
                    guard connectingHostID == id else { mosh.stop(); return }
                    address = local.absoluteString
                    tlsPin = pin
                } catch KoreSSHTunnelError.unknownHostKey(let challenge) {
                    guard connectingHostID == id else { return }
                    closeTunnel()
                    connectingHostID = nil
                    let reason = "Unknown SSH host key for \(challenge.host)."
                    hostErrors[id] = reason
                    trustPrompt = KoreTrustPrompt(
                        hostID: id,
                        hostName: profile.label,
                        address: spec.uriString,
                        sshChallenge: challenge
                    )
                    return
                } catch {
                    closeTunnel()
                    lastFailure = error.localizedDescription
                    continue
                }
                #else
                _ = (spec, pin)
                lastFailure = "mosh:// hosts need the Mac app."
                continue
                #endif
            }

            token = savedToken
            await connect()
            guard connectingHostID == id else { return }
            if connected {
                connectingHostID = nil
                activeHostID = id
                try? hostStore.markConnected(id: id)
                reloadHosts()
                return
            }

            // Stop failover immediately on an unpinned untrusted TLS certificate so the
            // user can inspect and trust the certificate for the primary endpoint.
            if let pin = lastUntrustedCertificate, profile.tlsPin == nil {
                closeTunnel()
                connectingHostID = nil
                let reason = error ?? "Couldn’t trust certificate for \(profile.label)."
                hostErrors[id] = reason
                trustPrompt = KoreTrustPrompt(
                    hostID: id,
                    hostName: profile.label,
                    address: profile.primaryEndpoint ?? address,
                    pin: pin
                )
                return
            }

            lastFailure = error ?? "Couldn’t connect to \(profile.label)."
        }

        closeTunnel()
        let reason = lastFailure ?? "Couldn’t connect to \(profile.label)."
        hostPool.markOffline(profileID: id, reason: reason)
        fail(id, reason)
    }

    /// Connects an additional host into `hostPool` concurrently without switching away
    /// from the currently active host.
    func connectHostInBackground(_ id: String) async {
        guard let profile = hostStore.host(id: id) else { return }
        hostErrors[id] = nil
        let savedToken = (try? hostStore.token(forHostID: id)) ?? ""
        do {
            try await hostPool.connectBackground(profile: profile, token: savedToken)
            try? hostStore.markConnected(id: id)
            reloadHosts()
        } catch {
            hostErrors[id] = error.localizedDescription
        }
    }

    private func fail(_ id: String, _ reason: String) {
        connectingHostID = nil
        hostErrors[id] = reason
        error = reason
    }

    /// Saves the form. Adding connects to the new host; editing the
    /// connected host reconnects. Returns why it couldn't, for the sheet.
    func save(_ draft: KoreHostDraft) async -> String? {
        switch draft.outcome(existing: hostStore.list()) {
        case .failure(let problem):
            return problem.localizedDescription
        case .success(.pair(let uri, let label)):
            return await pair(uri, label: label)
        case .success(.save(let profile, let token)):
            let saved: KoreHostProfile
            do { saved = try hostStore.upsert(profile, token: token) } catch {
                return error.localizedDescription
            }
            reloadHosts()
            hostErrors[saved.id] = nil
            if draft.editingID == nil || draft.editingID == activeHostID {
                Task { await self.connect(toHost: saved.id) }
            }
            return nil
        }
    }

    /// Redeems a pairing link or code, saves the host and its new token,
    /// and connects. Pairing a host already saved refreshes its token.
    func pair(_ uri: KorePairingURI, label: String?) async -> String? {
        let result: KorePairingClaimResult
        do {
            result = try await KorePairingClient().claimPairing(
                uri: uri, deviceName: Self.deviceName, clientKind: Self.clientKind, labelOverride: label)
        } catch {
            return "Couldn’t pair: \(error.localizedDescription)"
        }
        let existing = hostStore.list()
        let claimed = result.profile
        let match = existing.first { saved in
            (claimed.hostID != nil && saved.hostID == claimed.hostID)
                || KoreHostDirectory.sameEndpoint(saved, result.matchedAddress)
        }
        let profile = KoreHostProfile(
            id: match?.id ?? claimed.id,
            label: KoreHostDirectory.uniqueLabel(label ?? match?.label ?? claimed.label,
                                                 existing: existing, excluding: match?.id),
            endpoints: claimed.endpoints,
            tlsFingerprint: claimed.tlsFingerprint,
            hostID: claimed.hostID,
            preferredTransport: claimed.preferredTransport,
            isDefault: match?.isDefault ?? false,
            lastConnectedAt: claimed.lastConnectedAt,
            createdAt: match?.createdAt ?? Date()
        )
        let saved: KoreHostProfile
        do { saved = try hostStore.upsert(profile, token: result.token) } catch {
            return "Paired, but couldn’t save the host: \(error.localizedDescription)"
        }
        reloadHosts()
        await connect(toHost: saved.id)
        return connected ? nil : (hostErrors[saved.id] ?? error)
    }

    /// Parses a `kore://pair?...` string, redeems it, saves the host profile, and connects.
    /// Returns an error message on failure, or `nil` on success.
    func pairAndConnect(uriString: String, label: String? = nil) async -> String? {
        let trimmed = uriString.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return ShellL10n.tr("hosts.connect.error_pair_empty") }
        do {
            let uri = try KorePairingURI(parsing: trimmed)
            return await pair(uri, label: label?.isEmpty == false ? label : uri.name)
        } catch {
            return ShellL10n.tr("hosts.connect.error_pair_invalid", error.localizedDescription)
        }
    }

    /// Saves a manual host profile (`http://`, `https://`, `ssh://`, `mosh://`, `relay://`, `unix://`)
    /// with its Bearer Token and immediately connects. Returns an error message on failure, or `nil` on success.
    func connectAndSave(urlString: String, token: String, name: String?) async -> String? {
        let trimmedURL = urlString.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedURL.isEmpty else { return ShellL10n.tr("hosts.connect.error_url_empty") }
        var draft = KoreHostDraft(address: trimmedURL)
        draft.name = name?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        draft.token = token.trimmingCharacters(in: .whitespacesAndNewlines)
        switch draft.outcome(existing: hostStore.list()) {
        case .failure(let problem):
            return problem.localizedDescription
        case .success(.pair(let uri, let label)):
            return await pair(uri, label: label)
        case .success(.save(let profile, let savedToken)):
            let saved: KoreHostProfile
            do { saved = try hostStore.upsert(profile, token: savedToken) } catch {
                return error.localizedDescription
            }
            reloadHosts()
            hostErrors[saved.id] = nil
            await connect(toHost: saved.id)
            return connected ? nil : (hostErrors[saved.id] ?? error ?? ShellL10n.tr("hosts.connect.error_unreachable"))
        }
    }

    /// Pins the certificate or accepts the SSH host key the person approved, then connects again.
    func trust(_ prompt: KoreTrustPrompt) async {
        trustPrompt = nil
        switch prompt.kind {
        case .tlsCertificate(let pin):
            #if os(iOS)
            if var iosProfile = IOSHostStore.shared.store.host(id: prompt.hostID) {
                iosProfile.tlsFingerprint = pin.canonical
                if let saved = try? IOSHostStore.shared.store.upsert(iosProfile) {
                    IOSHostStore.shared.reload()
                    await IOSHostStore.shared.connect(self, to: saved)
                    return
                }
            }
            #endif
            guard var profile = hostStore.host(id: prompt.hostID) else { return }
            profile.tlsFingerprint = pin.canonical
            do { try hostStore.upsert(profile) } catch {
                hostErrors[prompt.hostID] = error.localizedDescription; return
            }
            reloadHosts()
            await connect(toHost: prompt.hostID)

        case .sshHostKey(let challenge):
            #if os(macOS)
            do {
                try KoreSSHTunnel.acceptHostKey(challenge)
            } catch {
                hostErrors[prompt.hostID] = "Couldn’t save SSH host key: \(error.localizedDescription)"
                return
            }
            await connect(toHost: prompt.hostID)
            #else
            _ = challenge
            #endif
        }
    }

    /// Handles incoming `kore://` URLs on macOS (`kore://pair?...` and `kore://session/...`).
    func handleIncomingURL(_ url: URL) async {
        guard url.scheme?.lowercased() == "kore" else { return }
        if url.host?.lowercased() == "pair" {
            do {
                let uri = try KorePairingURI(parsing: url.absoluteString)
                if let err = await pair(uri, label: uri.name) {
                    self.error = err
                }
            } catch {
                self.error = "Invalid pairing link: \(error.localizedDescription)"
            }
            return
        }
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return }
        let items = components.queryItems ?? []
        if let blockID = items.first(where: { $0.name == "block" })?.value, block(blockID) != nil {
            select(block: blockID)
            return
        }
        var sessionID = items.first(where: { $0.name == "session" })?.value
        if sessionID == nil, components.host?.lowercased() == "session" {
            let trimmed = components.path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            if !trimmed.isEmpty { sessionID = trimmed }
        }
        if let sessionID, sessions.contains(sessionID) {
            select(session: sessionID)
        }
    }

    /// Forgets host `id` and its token; disconnects first when connected.
    func removeHost(_ id: String) {
        if activeHostID == id || connectingHostID == id { disconnect() }
        hostPool.disconnect(profileID: id)
        try? hostStore.remove(id: id)
        hostErrors[id] = nil
        reloadHosts()
    }

    func disconnect(host id: String) {
        hostPool.disconnect(profileID: id)
        guard activeHostID == id || connectingHostID == id else { return }
        disconnect()
    }

    static var deviceName: String {
        configuredDeviceLabel
    }
}
