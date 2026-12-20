import Foundation
import Combine
import KoreProtocol
import KoreTerminalCore

/// Concurrent connection pool keeping multiple Kore hosts connected simultaneously so
/// users can switch hosts instantaneously and federated panes from different hosts can
/// render side-by-side inside the same workspace window.
@MainActor
final class HostConnectionPool: ObservableObject {
    enum ConnectionState: Equatable {
        case disconnected
        case connecting
        case connected
        case offline(String)
    }

    @MainActor
    final class HostSession {
        let profileID: String
        var profile: KoreHostProfile
        var state: ConnectionState = .disconnected
        var endpoint: KoreEndpoint?
        var api: KoreObjectAPI?
        var resources: KoreResources?
        var hostInfo: KoreHost?
        var sessions: [KoreSessionSummary] = []
        var views: [String: KoreSessionView] = [:]
        var terminalStream: KoreTerminalStreamController?
        #if os(macOS)
        var sshTunnel: KoreSSHTunnel?
        var unixBridge: KoreUnixSocketBridge?
        var moshTransport: KoreMoshTransport?
        #endif

        init(profile: KoreHostProfile) {
            self.profileID = profile.id
            self.profile = profile
        }

        func stopTransports() {
            terminalStream?.stop()
            terminalStream = nil
            #if os(macOS)
            sshTunnel?.stop()
            sshTunnel = nil
            unixBridge?.stop()
            unixBridge = nil
            moshTransport?.stop()
            moshTransport = nil
            #endif
        }
    }

    @Published private(set) var states: [String: ConnectionState] = [:]
    @Published private(set) var hostInfos: [String: KoreHost] = [:]
    private var pool: [String: HostSession] = [:]
    private var daemonHostIDToProfileID: [String: String] = [:]

    var connectedProfileIDs: Set<String> {
        Set(states.compactMap { $0.value == .connected ? $0.key : nil })
    }

    func state(for profileID: String) -> ConnectionState {
        states[profileID] ?? .disconnected
    }

    func session(for profileID: String) -> HostSession? {
        pool[profileID]
    }

    /// Looks up a pooled session by the daemon's reported `host_id`, `node_id`, `v2_1_host_id`, or `self_ip`.
    func session(forDaemonHostID daemonHostID: String) -> HostSession? {
        let key = daemonHostID.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard let profileID = daemonHostIDToProfileID[key] ?? daemonHostIDToProfileID[daemonHostID] else { return nil }
        return pool[profileID]
    }

    /// Friendly display name for a remote pane's `host_id` badge, returning `nil` if unknown.
    func friendlyDisplayName(forDaemonHostID daemonHostID: String, profiles: [KoreHostProfile]) -> String? {
        let needle = daemonHostID.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !needle.isEmpty else { return nil }
        if let profileID = daemonHostIDToProfileID[needle] ?? daemonHostIDToProfileID[daemonHostID],
           let session = pool[profileID] {
            if !session.profile.label.isEmpty { return session.profile.label }
            if let lbl = session.hostInfo?.label, !lbl.isEmpty { return lbl }
            if let hn = session.hostInfo?.hostname, !hn.isEmpty { return hn }
        }
        if let match = profiles.first(where: { profile in
            if let hid = profile.hostID, hid.lowercased() == needle { return true }
            if profile.id.lowercased() == needle { return true }
            return profile.endpoints.contains { ep in
                URL(string: ep)?.host?.lowercased() == needle
            }
        }) {
            return match.label
        }
        return nil
    }

    /// Friendly display name for a remote pane's `host_id` badge.
    func displayName(forDaemonHostID daemonHostID: String, profiles: [KoreHostProfile]) -> String {
        if let friendly = friendlyDisplayName(forDaemonHostID: daemonHostID, profiles: profiles) {
            return friendly
        }
        return daemonHostID.count > 12 ? String(daemonHostID.prefix(12)) : daemonHostID
    }

    private func indexHostIdentifiers(profile: KoreHostProfile, hostInfo: KoreHost?, serverStatus: KoreServerStatus? = nil) {
        let candidates: [String?] = [
            hostInfo?.hostID,
            hostInfo?.nodeID,
            hostInfo?.v21HostID,
            hostInfo?.selfIP,
            serverStatus?.hostID,
            serverStatus?.nodeID,
            profile.hostID,
        ]
        for raw in candidates.compactMap({ $0?.trimmingCharacters(in: .whitespacesAndNewlines) }) where !raw.isEmpty {
            daemonHostIDToProfileID[raw] = profile.id
            daemonHostIDToProfileID[raw.lowercased()] = profile.id
        }
    }

    /// Records the primary workspace's already-established connection in the pool so
    /// switching away or rendering federated panes knows this host's live metadata.
    func registerConnected(
        profile: KoreHostProfile,
        endpoint: KoreEndpoint,
        api: KoreObjectAPI,
        resources: KoreResources,
        hostInfo: KoreHost?,
        serverStatus: KoreServerStatus? = nil,
        sessions: [KoreSessionSummary],
        views: [String: KoreSessionView]
    ) {
        let entry = pool[profile.id] ?? HostSession(profile: profile)
        entry.profile = profile
        entry.endpoint = endpoint
        entry.api = api
        entry.resources = resources
        entry.hostInfo = hostInfo
        entry.sessions = sessions
        entry.views = views
        entry.state = .connected
        pool[profile.id] = entry
        states[profile.id] = .connected
        if let hostInfo {
            hostInfos[profile.id] = hostInfo
        }
        indexHostIdentifiers(profile: profile, hostInfo: hostInfo, serverStatus: serverStatus)
    }

    /// Connects a secondary/background host into the pool using multi-endpoint failover
    /// so federated panes on that host can stream concurrently alongside the active host.
    func connectBackground(profile: KoreHostProfile, token: String) async throws {
        let entry = pool[profile.id] ?? HostSession(profile: profile)
        entry.stopTransports()
        entry.profile = profile
        entry.state = .connecting
        pool[profile.id] = entry
        states[profile.id] = .connecting

        let routes = KoreHostRoute.prioritizedRoutes(for: profile)
        var lastError: Error?

        for route in routes {
            do {
                let endpoint = try await openEndpoint(for: route, token: token, entry: entry)
                let config = URLSessionConfiguration.ephemeral
                config.timeoutIntervalForRequest = 12
                let delegate = KoreConnectionSessionDelegate(pin: endpoint.tlsPin)
                let urlSession = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
                let http = KoreHTTPClient(endpoint: endpoint, session: urlSession)
                let api = KoreObjectAPI(http: http)
                let resources = KoreResources(http: http)

                let list = try await api.sessions()
                var views: [String: KoreSessionView] = [:]
                for s in list {
                    if let v = try? await api.view(session: s.sessionID) { views[s.sessionID] = v }
                }
                let hostInfo = try? await resources.host()

                entry.endpoint = endpoint
                entry.api = api
                entry.resources = resources
                entry.hostInfo = hostInfo
                entry.sessions = list
                entry.views = views
                entry.state = .connected

                let streamConfig = URLSessionConfiguration.ephemeral
                streamConfig.waitsForConnectivity = false
                let streamSession = URLSession(
                    configuration: streamConfig,
                    delegate: KoreConnectionSessionDelegate(pin: endpoint.tlsPin),
                    delegateQueue: nil
                )
                let stream = KoreTerminalStreamController(
                    endpoint: endpoint,
                    identity: KoreClientIdentity.process(kind: WorkspaceModel.clientKind),
                    clientKind: WorkspaceModel.clientKind,
                    session: streamSession,
                    frameScheduler: KoreDisplayFrameClock(),
                    readsLayoutTree: false
                )
                entry.terminalStream = stream
                stream.start()

                states[profile.id] = .connected
                if let hostInfo {
                    hostInfos[profile.id] = hostInfo
                }
                indexHostIdentifiers(profile: profile, hostInfo: hostInfo)
                return
            } catch {
                entry.stopTransports()
                lastError = error
            }
        }

        let message = lastError?.localizedDescription ?? "Could not reach \(profile.label)."
        entry.state = .offline(message)
        states[profile.id] = .offline(message)
        throw lastError ?? KoreAPIError.rejected(message: message)
    }

    func markOffline(profileID: String, reason: String) {
        if let entry = pool[profileID] {
            entry.stopTransports()
            entry.state = .offline(reason)
        }
        states[profileID] = .offline(reason)
    }

    func disconnect(profileID: String) {
        if let entry = pool.removeValue(forKey: profileID) {
            entry.stopTransports()
            if let hostID = entry.hostInfo?.hostID {
                daemonHostIDToProfileID.removeValue(forKey: hostID)
            }
        }
        hostInfos.removeValue(forKey: profileID)
        states[profileID] = .disconnected
    }

    func disconnectAll() {
        for (_, entry) in pool {
            entry.stopTransports()
        }
        pool.removeAll()
        daemonHostIDToProfileID.removeAll()
        hostInfos.removeAll()
        states.removeAll()
    }

    /// Returns a pooled terminal stream controller for a federated block belonging to `daemonHostID`.
    func streamController(forDaemonHostID daemonHostID: String) -> KoreTerminalStreamController? {
        session(forDaemonHostID: daemonHostID)?.terminalStream
    }

    private func openEndpoint(for route: KoreHostRoute, token: String, entry: HostSession) async throws -> KoreEndpoint {
        switch route {
        case .direct(let url, let pin):
            return try KoreEndpoint(baseURL: url, token: token, tlsPin: url.scheme?.lowercased() == "https" ? pin : nil)
        case .relay(let spec, let pin):
            guard let url = spec.baseURL else { throw KoreEndpoint.EndpointError.invalidURL }
            return try KoreEndpoint(baseURL: url, token: token, tlsPin: spec.tls ? pin : nil, relayHostID: spec.hostID)
        case .sshTunnel(let spec, let pin):
            #if os(macOS)
            let tunnel = KoreSSHTunnel(spec: spec)
            entry.sshTunnel = tunnel
            let local = try await tunnel.start(timeout: 15, scheme: pin == nil ? "http" : "https")
            return try KoreEndpoint(baseURL: local, token: token, tlsPin: pin)
            #else
            _ = (spec, pin)
            throw KoreAPIError.rejected(message: "ssh:// hosts require the Mac app.")
            #endif
        case .unixSocket(let path):
            #if os(macOS)
            let bridge = KoreUnixSocketBridge(socketPath: path)
            entry.unixBridge = bridge
            let local = try bridge.start()
            return try KoreEndpoint(baseURL: local, token: token)
            #else
            _ = path
            throw KoreAPIError.rejected(message: "unix:// sockets require the Mac app.")
            #endif
        case .mosh(let spec, let pin):
            #if os(macOS)
            let mosh = KoreMoshTransport(spec: spec)
            entry.moshTransport = mosh
            let local = try await mosh.startControlPlane(timeout: 15, scheme: pin == nil ? "http" : "https")
            return try KoreEndpoint(baseURL: local, token: token, tlsPin: pin)
            #else
            _ = (spec, pin)
            throw KoreAPIError.rejected(message: "mosh:// hosts require the Mac app.")
            #endif
        case .unsupported(let reason):
            throw KoreAPIError.rejected(message: reason)
        }
    }
}
