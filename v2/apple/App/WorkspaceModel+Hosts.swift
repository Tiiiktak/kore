import Foundation
import KoreProtocol
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

/// A certificate the system doesn't trust, shown in "Trust This Host?".
struct KoreTrustPrompt: Identifiable, Equatable {
    let id = UUID()
    let hostID: String
    let hostName: String
    let address: String
    let pin: KoreTLSPin
}

/// Saved hosts: adding, pairing, editing, removing and switching. The
/// store keeps metadata in user defaults and tokens in the Keychain.
extension WorkspaceModel {
    func reloadHosts() { hosts = hostStore.list() }

    var activeHost: KoreHostProfile? { hosts.first { $0.id == activeHostID } }

    func host(id: String) -> KoreHostProfile? { hosts.first { $0.id == id } }

    func hasSavedToken(_ id: String) -> Bool { ((try? hostStore.token(forHostID: id)) ?? nil)?.isEmpty == false }

    func closeTunnel() {
        #if os(macOS)
        sshTunnel?.stop()
        sshTunnel = nil
        #endif
    }

    /// Connects to saved host `id`, dropping the current connection first.
    func connect(toHost id: String) async {
        guard let profile = hostStore.host(id: id) else { return }
        tearDownConnection()
        closeTunnel()
        activeHostID = nil
        connectingHostID = id
        hostErrors[id] = nil
        error = nil
        Self.autoConnectUsed = true
        let savedToken: String
        do { savedToken = try hostStore.token(forHostID: id) ?? "" } catch {
            fail(id, "Couldn’t read the token from the Keychain: \(error.localizedDescription)"); return
        }
        switch KoreHostRoute.resolve(profile) {
        case .unsupported(let reason):
            fail(id, reason); return
        case .direct(let url, let pin):
            address = url.absoluteString
            tlsPin = pin
        case .sshTunnel(let spec, let pin):
            #if os(macOS)
            let tunnel = KoreSSHTunnel(spec: spec)
            sshTunnel = tunnel
            do {
                let local = try await tunnel.start(timeout: 15, scheme: pin == nil ? "http" : "https")
                guard connectingHostID == id else { tunnel.stop(); return }
                address = local.absoluteString
                tlsPin = pin
            } catch {
                guard connectingHostID == id else { return }
                closeTunnel()
                fail(id, "Couldn’t open the SSH tunnel to \(spec.host): \(error.localizedDescription)"); return
            }
            #else
            _ = (spec, pin)
            fail(id, "ssh:// hosts need the Mac app."); return
            #endif
        }
        token = savedToken
        await connect()
        guard connectingHostID == id else { return }
        connectingHostID = nil
        if connected {
            activeHostID = id
            try? hostStore.markConnected(id: id)
            reloadHosts()
            return
        }
        closeTunnel()
        let reason = error ?? "Couldn’t connect to \(profile.label)."
        hostErrors[id] = reason
        if let pin = lastUntrustedCertificate, profile.tlsPin == nil {
            trustPrompt = KoreTrustPrompt(hostID: id, hostName: profile.label,
                                          address: profile.primaryEndpoint ?? "", pin: pin)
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
        Task { await self.connect(toHost: saved.id) }
        return nil
    }

    /// Pins the certificate the person accepted and connects again.
    func trust(_ prompt: KoreTrustPrompt) async {
        trustPrompt = nil
        guard var profile = hostStore.host(id: prompt.hostID) else { return }
        profile.tlsFingerprint = prompt.pin.canonical
        do { try hostStore.upsert(profile) } catch {
            hostErrors[prompt.hostID] = error.localizedDescription; return
        }
        reloadHosts()
        await connect(toHost: prompt.hostID)
    }

    /// Forgets host `id` and its token; disconnects first when connected.
    func removeHost(_ id: String) {
        if activeHostID == id || connectingHostID == id { disconnect() }
        try? hostStore.remove(id: id)
        hostErrors[id] = nil
        reloadHosts()
    }

    func disconnect(host id: String) {
        guard activeHostID == id || connectingHostID == id else { return }
        disconnect()
    }

    static var deviceName: String {
        #if os(macOS)
        return Host.current().localizedName ?? "Mac"
        #else
        return UIDevice.current.name
        #endif
    }
}
