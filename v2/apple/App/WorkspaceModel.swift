import Foundation
import Combine
import SwiftUI
import KoreProtocol
import KoreTerminalCore
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

struct KoreUnsafePaste: Identifiable, Equatable {
    let id = UUID()
    let blockID: String
    let text: String
}

struct KoreUIPrompt: Identifiable, Equatable {
    let id: String
    var title: String
    var message: String
    var kind: String
}

/// What the shell shows for one placed block: where it is in the v2.1
/// object model, its label, and what its terminal reports (OSC title and
/// working directory, program status).
struct KorePaneInfo: Equatable {
    let id: String
    let sessionID: String
    let windowID: String
    let layerKind: KoreLayerKind
    /// The block's label; `isCustomLabel` says whether a person set it.
    let label: String
    let isCustomLabel: Bool
    let flavor: String
    /// Polymorphic panel configuration (`{"path": "..."}` for `file`, `{"url": "..."}` for `browser`).
    let panelConfig: [String: KoreJSONValue]?
    /// OSC 0/2 title and OSC 7 directory from the terminal stream.
    let title: String
    let cwd: String
    /// `program_status` activity, nil when the program reported none.
    let activity: String?
    let reachable: Bool
    /// Owning daemon `host_id` when the block is federated from a specific host.
    let hostID: String?

    var panelKind: KorePanelKind { KorePanelKind(flavor: flavor) }

    var panelFilePath: String? {
        if case .string(let s) = panelConfig?["path"], !s.isEmpty { return s }
        return nil
    }

    var panelBrowserURL: String? {
        if case .string(let s) = panelConfig?["url"], !s.isEmpty { return s }
        return nil
    }
}

/// A tab row: one window of a session (Rex: Session → Tab).
struct KoreTabRef: Hashable {
    let sessionID: String
    let windowID: String
}

/// Undo-close floating banner payload shown for 12s after closing a pane, tab, or session.
struct KoreUndoCloseBanner: Equatable, Identifiable {
    let id = UUID()
    let label: String
    let createdAt = Date()
}

/// A pinned project directory shown in the sidebar Project view and Quick Launch popover.
struct KorePinnedProject: Codable, Identifiable, Hashable {
    var id: String { "\(hostID)::\(path)" }
    var hostID: String
    var path: String
    var alias: String?

    var displayName: String {
        if let alias, !alias.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return alias
        }
        let trimmed = path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        if trimmed.isEmpty || trimmed == "~" { return "~" }
        return (trimmed as NSString).lastPathComponent
    }
}

/// Built-in terminal & coding agent launch presets (matches Web `NewTerminalPopover.tsx`).
struct KoreAgentPreset: Identifiable, Hashable {
    let id: String
    let label: String
    let driver: String
    let command: [String]?
    let symbol: String
    let tint: Color

    static let all: [KoreAgentPreset] = [
        KoreAgentPreset(id: "shell", label: "Shell", driver: "shell", command: nil, symbol: "terminal", tint: .secondary),
        KoreAgentPreset(id: "claude", label: "Claude", driver: "claude", command: ["claude"], symbol: "sun.max.fill", tint: KoreAgentBrand.claude.brandColor),
        KoreAgentPreset(id: "codex", label: "Codex", driver: "codex", command: ["codex"], symbol: "cube.fill", tint: KoreAgentBrand.codex.brandColor),
        KoreAgentPreset(id: "agy", label: "AGY", driver: "antigravity", command: ["agy"], symbol: "sparkles", tint: KoreAgentBrand.antigravity.brandColor),
        KoreAgentPreset(id: "gemini", label: "Gemini", driver: "gemini", command: ["gemini"], symbol: "sparkle", tint: KoreAgentBrand.gemini.brandColor),
        KoreAgentPreset(id: "opencode", label: "OpenCode", driver: "opencode", command: ["opencode"], symbol: "chevron.left.forwardslash.chevron.right", tint: KoreAgentBrand.opencode.brandColor),
    ]
}

@MainActor
final class WorkspaceModel: ObservableObject {
    @Published var address = ""
    @Published var token = ""
    /// The certificate or SPKI pin of an HTTPS host with a self-signed
    /// certificate (`KoreTLSPin`); nil trusts the system's CAs.
    var tlsPin: KoreTLSPin?
    /// Target host ID when connecting via a `relay://` endpoint (`/api/relay/{host_id}/...`, `/ws/client/{host_id}`).
    var relayHostID: String?
    @Published var host: KoreHost?
    @Published private(set) var serverStatus: KoreServerStatus?
    @Published private(set) var serverVersion: KoreServerVersion?
    @Published private(set) var rosterNodeLabels: [String: String] = [:]
    /// `session.list`, in the server's order.
    @Published private(set) var sessionList: [KoreSessionSummary] = []
    /// `session.view` per session; the highest revision seen wins.
    @Published private(set) var views: [String: KoreSessionView] = [:]
    @Published var selectedSession: String?
    @Published var selectedBlock: String?
    @Published var error: String?
    @Published var busy = false
    @Published var connected = false
    /// Fine-grained `@Observable` store for live per-pane state & terminal stream status.
    /// Kept out of `WorkspaceModel.objectWillChange` so terminal output/keystroke acks
    /// never invalidate the sidebar, top bar, window backdrop, or sibling panes.
    let livePanes = PaneLiveStateStore()
    /// Fine-grained `@Observable` store for live RTT & host telemetry.
    let telemetry = HostTelemetryStore()

    var terminalState: KoreTerminalStreamController.State { livePanes.terminalState }
    var terminalPanes: [String: KoreTerminalPaneState] { livePanes.panes }
    var terminalRTTms: Int? { telemetry.terminalRTTms }
    var terminalShouldRetry: Bool { livePanes.terminalShouldRetry }
    var terminalNotifications: [KoreTerminalNotification] { livePanes.terminalNotifications }
    @Published var pendingPrompt: KoreUIPrompt?
    /// A paste waiting for the person's go-ahead ("Paste Unsafe Text?").
    @Published var unsafePaste: KoreUnsafePaste?
    @Published private(set) var lastOpenURL: URL?
    /// Tabs muted by the user (suppresses notification toasts & unread badges).
    @Published var mutedTabs: Set<KoreTabRef> = []
    /// Tabs marked unread manually or by background notifications.
    @Published var unreadTabs: Set<KoreTabRef> = []
    /// Per-window focus navigation history (`focus_history.reverse` + local forward stack).
    @Published private(set) var canNavigateBack = false
    @Published private(set) var canNavigateForward = false
    /// Count of recent undoable closes initiated by this client.
    @Published private(set) var undoCloseCount = 0
    /// Floating undo-close banner auto-dismissed after 12 seconds (matches Web `V21WindowStage.tsx`).
    @Published private(set) var undoBanner: KoreUndoCloseBanner?
    /// User-pinned project directories shown in Sidebar Project mode & Quick Launcher.
    @Published var pinnedProjects: [KorePinnedProject] = []
    /// Recent working directories keyed by host ID (or `"local"`).
    @Published private(set) var recentDirsByHost: [String: [String]] = [:]
    /// Saved hosts (`KoreHostStore`; local `0600` JSON on macOS, Keychain on iOS), see
    /// `WorkspaceModel+Hosts.swift`.
    @Published var hosts: [KoreHostProfile] = []
    /// The saved host the connection belongs to; nil for a typed address
    /// or a launch-flag connection.
    @Published var activeHostID: String?
    /// The saved host a connection is being opened to.
    @Published var connectingHostID: String?
    /// Why the last connection to each saved host failed.
    @Published var hostErrors: [String: String] = [:]
    /// A server certificate the system doesn't trust, waiting for the
    /// person's decision (first use of an unpinned HTTPS host).
    @Published var trustPrompt: KoreTrustPrompt?
    /// What the last `connect()` found about an untrusted certificate.
    var lastUntrustedCertificate: KoreTLSPin?
    let hostStore: KoreHostStore
    /// Multi-host connection pool keeping concurrent host connections alive.
    let hostPool = HostConnectionPool()
    #if os(macOS)
    var sshTunnel: KoreSSHTunnel?
    var unixBridge: KoreUnixSocketBridge?
    var moshTransport: KoreMoshTransport?
    #endif
    private(set) var activeEndpoint: KoreEndpoint?
    private var api: KoreObjectAPI?
    private var resources: KoreResources?
    private var terminalStream: KoreTerminalStreamController?
    // Identity: each terminal stream controller gets a fresh client
    // identity (see `startTerminalStream`). The controller reuses it across
    // its own reconnects and keeps `client_seq` counting per block, so
    // retries dedup. The daemon's input dedup cache is keyed by
    // (client_id, block) and keeps up to 512 seqs for 5 minutes; a new
    // controller starts its counters at 1, so it must never reuse an
    // identity an earlier controller used, or its first keystrokes would be
    // dropped as duplicates.
    #if os(macOS)
    static let clientKind = "macos"
    #else
    static let clientKind = "ios"
    #endif
    /// Set by a manual disconnect so launch-time auto-connect does not
    /// reconnect behind the user's back.
    static var autoConnectUsed = false
    /// Last size each pane's view reported, kept for blocks that are not
    /// tracked yet; pruned to the blocks that exist.
    private var terminalSizes: [String: (cols: Int, rows: Int)] = [:]
    #if os(iOS)
    /// Visible pane views claiming PTY size reporting for each block, so
    /// releasing a hidden pane in one iPad scene never drops another
    /// visible scene's size.
    private var visibleSizeReporters: [String: Set<UUID>] = [:]
    #endif
    private var terminalObservers: [AnyCancellable] = []
    private var generation = 0
    /// Sessions whose view is being read, and those to read again after.
    private var viewReads: Set<String> = []
    private var viewRereads: Set<String> = []
    private var pollTask: Task<Void, Never>?
    private var undoBannerDismissTask: Task<Void, Never>?
    private static let pinnedProjectsDefaultsKey = "kore.sidebar.pinnedProjects.v1"
    private static let recentDirsDefaultsKey = "kore.sidebar.recentDirs.v1"
    private struct FocusPlace: Equatable, Hashable {
        let sessionID: String
        let windowID: String
        let blockID: String
    }
    private var focusBackStack: [FocusPlace] = []
    private var focusForwardStack: [FocusPlace] = []
    private var focusReverseCursor: UInt64?
    private var isNavigatingFocusHistory = false
    /// How often views are read again when no event says so: 5s when the
    /// WebSocket event stream is not open, 30s fallback while live.
    static let pollInterval: TimeInterval = 5
    static let healthyPollInterval: TimeInterval = 30

    init(hostStore: KoreHostStore? = nil) {
        let hostStore = hostStore ?? Self.makeHostStore()
        self.hostStore = hostStore
        hosts = hostStore.list()
        if let data = UserDefaults.standard.data(forKey: Self.pinnedProjectsDefaultsKey),
           let decoded = try? JSONDecoder().decode([KorePinnedProject].self, from: data) {
            pinnedProjects = decoded
        }
        if let data = UserDefaults.standard.data(forKey: Self.recentDirsDefaultsKey),
           let decoded = try? JSONDecoder().decode([String: [String]].self, from: data) {
            recentDirsByHost = decoded
        }
    }

    /// The app's store. `-KoreHostStoreSuite NAME` keeps hosts in another
    /// defaults suite and Keychain service, for tests.
    nonisolated static func makeHostStore(arguments: [String] = ProcessInfo.processInfo.arguments) -> KoreHostStore {
        if let index = arguments.firstIndex(of: "-KoreHostStoreSuite"), index + 1 < arguments.count,
           let defaults = UserDefaults(suiteName: arguments[index + 1]) {
            return KoreHostStore(defaults: defaults, keychainService: "com.kore.hosts.tokens." + arguments[index + 1])
        }
        return KoreHostStore()
    }

    // MARK: Object model

    /// Session IDs in sidebar order.
    var sessions: [String] { sessionList.map(\.sessionID) }

    func view(_ session: String?) -> KoreSessionView? { session.flatMap { views[$0] } }

    func sessionLabel(_ session: String) -> String {
        views[session]?.label.nonEmptyLabel ?? sessionList.first { $0.sessionID == session }?.label.nonEmptyLabel ?? session
    }

    /// The window the shell draws: the selected session's active window.
    var selectedWindow: KoreWindowView? { view(selectedSession)?.activeWindow }

    /// The windows of a session, in tab order.
    func windows(in session: String) -> [KoreWindowView] { views[session]?.windows ?? [] }

    /// The tabs of `session`, in tab order.
    func tabs(in session: String) -> [KoreTabRef] {
        windows(in: session).map { KoreTabRef(sessionID: session, windowID: $0.windowID) }
    }

    /// Every placed pane of every window, in sidebar order.
    var allPaneIDs: [String] {
        sessions.flatMap { windows(in: $0).flatMap(\.blockIDs) }
    }

    /// The pane a tab opens on: its focused pane, else its first.
    func representativeBlock(of tab: KoreTabRef) -> String? {
        guard let window = window(tab) else { return nil }
        if let focused = window.focusedBlockID, window.blockIDs.contains(focused) { return focused }
        return window.blockIDs.first
    }

    /// Every tab in sidebar order, for `client.tab.next` and `.goto`.
    var tabOrder: [KoreTabRef] {
        sessions.flatMap { session in windows(in: session).map { KoreTabRef(sessionID: session, windowID: $0.windowID) } }
    }

    var selectedTab: KoreTabRef? {
        guard let session = selectedSession, let window = view(session)?.activeWindowID else { return nil }
        return KoreTabRef(sessionID: session, windowID: window)
    }

    func window(_ tab: KoreTabRef) -> KoreWindowView? {
        views[tab.sessionID]?.windows.first { $0.windowID == tab.windowID }
    }

    /// The zoomed pane of the shown window: the focused zoom, else the
    /// tiled zoom behind a focused floating layer.
    var effectiveZoomedBlock: String? {
        guard let window = selectedWindow else { return nil }
        return window.zoomedBlockID ?? window.tiledZoomedBlockID
    }

    /// Panes in the shown window, every layer.
    var selectedWindowPaneCount: Int { selectedWindow?.blockIDs.count ?? 0 }

    func block(_ id: String) -> KorePaneInfo? {
        for (session, view) in views {
            for window in view.windows {
                for layer in window.layers {
                    guard let block = layer.blocks.first(where: { $0.blockID == id }) else { continue }
                    return info(block, session: session, window: window.windowID, layer: layer.kind)
                }
            }
        }
        return nil
    }

    private func info(_ block: KoreBlockView, session: String, window: String, layer: KoreLayerKind) -> KorePaneInfo {
        let entry = livePanes.entry(for: block.blockID)
        return KorePaneInfo(id: block.blockID, sessionID: session, windowID: window, layerKind: layer,
                            label: block.label, isCustomLabel: !Self.isDefaultBlockLabel(block),
                            flavor: block.flavor, panelConfig: block.panelConfig,
                            title: entry.title, cwd: entry.cwd,
                            activity: entry.activity, reachable: block.isReachable,
                            hostID: block.hostID.isEmpty ? nil : block.hostID)
    }

    /// Exposes the active REST/RPC object API for Settings views (pairing, tunnels, server status, etc.).
    var objectAPI: KoreObjectAPI? { api }

    /// Live control-plane telemetry from the active WebSocket stream.
    var controlLastSeq: UInt64 { terminalStream?.control.lastSeq ?? 0 }
    var controlClientID: String? { terminalStream?.control.clientID }
    var controlBootID: String? { terminalStream?.control.bootID ?? terminalStream?.lastBootID ?? serverStatus?.bootID }

    static let deviceLabelDefaultsKey = "kore.client.deviceLabel"

    static var defaultDeviceLabel: String {
        #if os(macOS)
        Host.current().localizedName ?? "Mac"
        #else
        UIDevice.current.name
        #endif
    }

    static var configuredDeviceLabel: String {
        let saved = UserDefaults.standard.string(forKey: deviceLabelDefaultsKey)?
            .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return saved.isEmpty ? defaultDeviceLabel : saved
    }

    /// Updates and persists the device label, pushing `client.set_label` to the connected daemon.
    func setClientLabel(_ rawLabel: String) async throws {
        let trimmed = rawLabel.trimmingCharacters(in: .whitespacesAndNewlines)
        let effective = trimmed.isEmpty ? Self.defaultDeviceLabel : trimmed
        UserDefaults.standard.set(effective, forKey: Self.deviceLabelDefaultsKey)
        if let stream = terminalStream {
            let response = try await stream.callControl(method: "client.set_label", payload: ["label": .string(effective)])
            if let err = response.error {
                throw err
            }
            return
        }
        if let api {
            try await api.setClientLabel(effective)
        }
    }

    /// Returns whether `rawHostID` identifies the currently connected daemon (matching its
    /// v2.0 `host_id`, v2.1 `v2_1_host_id`, federation `node_id`, `self_ip`, or active profile).
    func isLocalDaemonHostID(_ rawHostID: String) -> Bool {
        let needle = rawHostID.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !needle.isEmpty else { return true }
        if needle == "local" || needle == "localhost" { return true }
        let localIDs: [String?] = [
            host?.hostID,
            host?.nodeID,
            host?.v21HostID,
            host?.selfIP,
            host?.hostname,
            serverStatus?.hostID,
            serverStatus?.nodeID,
            activeHost?.hostID,
            activeHost?.id,
        ]
        if localIDs.compactMap({ $0?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }).contains(needle) {
            return true
        }
        if let urlHost = URL(string: address)?.host?.lowercased(), urlHost == needle {
            return true
        }
        return false
    }

    /// Maps any daemon `host_id` / `node_id` / `self_ip` to a friendly human-readable host name
    /// (saved profile name → daemon label → hostname), never surfacing raw UUIDs like `03d23c11-502`
    /// when a friendly name exists.
    func friendlyHostLabel(for hostID: String?) -> String? {
        let trimmed = hostID?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if trimmed.isEmpty || isLocalDaemonHostID(trimmed) {
            if let profileLabel = activeHost?.label.trimmingCharacters(in: .whitespacesAndNewlines), !profileLabel.isEmpty {
                return profileLabel
            }
            if let daemonLabel = host?.label.trimmingCharacters(in: .whitespacesAndNewlines),
               !daemonLabel.isEmpty, !Self.looksLikeUUID(daemonLabel) {
                return daemonLabel
            }
            if let hostname = host?.hostname.trimmingCharacters(in: .whitespacesAndNewlines), !hostname.isEmpty {
                return hostname
            }
            if let urlHost = URL(string: address)?.host, !urlHost.isEmpty {
                return urlHost
            }
            return nil
        }

        if let pooled = hostPool.friendlyDisplayName(forDaemonHostID: trimmed, profiles: hosts), !pooled.isEmpty {
            return pooled
        }
        if let rosterName = rosterNodeLabels[trimmed] ?? rosterNodeLabels[trimmed.lowercased()], !rosterName.isEmpty {
            return rosterName
        }
        if let active = activeHost?.label.trimmingCharacters(in: .whitespacesAndNewlines),
           !active.isEmpty, Self.looksLikeUUID(trimmed), hosts.count <= 1 {
            // Single-host workspace where a block carries the daemon's own UUID before `server.status` resolved.
            return active
        }
        if let daemonLabel = host?.label.trimmingCharacters(in: .whitespacesAndNewlines),
           !daemonLabel.isEmpty, !Self.looksLikeUUID(daemonLabel), Self.looksLikeUUID(trimmed), hosts.count <= 1 {
            return daemonLabel
        }
        return Self.looksLikeUUID(trimmed) ? (host?.hostname ?? String(trimmed.prefix(8))) : trimmed
    }

    private static func looksLikeUUID(_ value: String) -> Bool {
        let s = value.trimmingCharacters(in: .whitespacesAndNewlines)
        if UUID(uuidString: s) != nil { return true }
        // Also detect truncated hyphenated UUID prefixes like "03d23c11-502"
        let parts = s.split(separator: "-")
        guard parts.count >= 2, parts[0].count == 8 else { return false }
        let hex = CharacterSet(charactersIn: "0123456789abcdefABCDEF")
        return parts.allSatisfy { !$0.isEmpty && $0.unicodeScalars.allSatisfy(hex.contains) }
    }

    /// Returns a display badge name ONLY when `blockID` is a federated remote pane hosted on a
    /// different daemon than the active one. Local daemon panes return `nil` (never a raw UUID).
    func remoteHostBadge(for blockID: String) -> String? {
        guard let info = block(blockID), let remoteID = info.hostID, !remoteID.isEmpty else { return nil }
        if isLocalDaemonHostID(remoteID) { return nil }
        return friendlyHostLabel(for: remoteID)
    }

    /// Whether `blockID`'s owning daemon is currently reachable.
    func isBlockReachable(_ blockID: String) -> Bool {
        guard let info = block(blockID) else { return true }
        if !info.reachable { return false }
        if let remoteID = info.hostID, let localID = host?.hostID, remoteID != localID,
           let pooled = hostPool.session(forDaemonHostID: remoteID) {
            if case .offline = pooled.state { return false }
        }
        return true
    }

    /// A block's label starts as its flavor's short name ("shell"), and an
    /// empty set gives `Block 89abcdef` (PROTOCOL_V2.md, Entities and IDs).
    static func isDefaultBlockLabel(_ block: KoreBlockView) -> Bool {
        let short = block.flavor.split(separator: ".").last.map(String.init) ?? ""
        return block.label.isEmpty || block.label == short || block.label == KoreDefaultLabel.make("Block", block.blockID)
    }

    /// A window's label defaults to `Window 89abcdef` from its ID.
    static func isDefaultWindowLabel(_ window: KoreWindowView) -> Bool {
        window.label.isEmpty || window.label == KoreDefaultLabel.make("Window", window.windowID)
    }

    // MARK: Connection

    func connect() async {
        guard !busy else { return }
        guard let url = URL(string: address.trimmingCharacters(in: .whitespacesAndNewlines)),
              let endpoint = try? KoreEndpoint(baseURL: url, token: token,
                                               tlsPin: url.scheme?.lowercased() == "https" ? tlsPin : nil,
                                               relayHostID: relayHostID) else {
            error = "Enter a valid HTTP, HTTPS, or relay address."; return
        }
        tearDownConnection()
        let current = generation
        lastUntrustedCertificate = nil
        // Never send the token to a server reached via an HTTP redirect;
        // enforce the host's TLS pin, and note a certificate the system
        // refuses so the person can decide to trust it.
        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = 15
        let delegate = KoreConnectionSessionDelegate(pin: endpoint.tlsPin)
        let session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
        let http = KoreHTTPClient(endpoint: endpoint, session: session)
        let client = KoreObjectAPI(http: http)
        let resources = KoreResources(http: http)
        busy = true; error = nil
        do {
            // Fetch session list and host metadata concurrently so connection startup
            // completes in ~1 RTT instead of 5+ sequential round trips.
            async let listTask = client.sessions()
            async let hostTask: KoreHost? = try? await resources.host()
            async let statusTask: KoreServerStatus? = try? await client.serverStatus()
            async let versionTask: KoreServerVersion? = try? await client.serverVersion()
            async let rosterTask: KoreRosterSnapshot? = try? await client.roster()

            let list = try await listTask
            let read: [String: KoreSessionView] = await withTaskGroup(of: (String, KoreSessionView?).self) { group in
                for summary in list {
                    group.addTask {
                        let view = try? await client.view(session: summary.sessionID)
                        return (summary.sessionID, view)
                    }
                }
                var dict: [String: KoreSessionView] = [:]
                for await (sid, view) in group {
                    if let view { dict[sid] = view }
                }
                return dict
            }
            let newHost = await hostTask
            let newStatus = await statusTask
            let newVersion = await versionTask
            let newRoster = await rosterTask
            guard generation == current else { return }
            host = newHost
            serverStatus = newStatus
            serverVersion = newVersion
            if let newRoster {
                var map: [String: String] = [:]
                for (ip, entry) in newRoster.labels.nodes where !entry.name.isEmpty {
                    map[ip] = entry.name
                    map[ip.lowercased()] = entry.name
                }
                for node in newRoster.nodes where !node.hostname.isEmpty && map[node.nodeIP] == nil {
                    map[node.nodeIP] = node.hostname
                }
                rosterNodeLabels = map
            }
            sessionList = list; views = read
            activeEndpoint = endpoint
            api = client; self.resources = resources; connected = true
            if let activeID = activeHostID ?? connectingHostID, let profile = hostStore.host(id: activeID) {
                hostPool.registerConnected(
                    profile: profile,
                    endpoint: endpoint,
                    api: client,
                    resources: resources,
                    hostInfo: newHost,
                    serverStatus: newStatus,
                    sessions: list,
                    views: read
                )
            }
            reconcileSelection(synchronizeStream: false)
            startTerminalStream(endpoint: endpoint)
            startPolling()
        } catch {
            guard generation == current else { return }
            lastUntrustedCertificate = delegate.refusedCertificate
            self.error = lastUntrustedCertificate != nil
                ? (endpoint.tlsPin == nil
                    ? "\(url.host ?? "The server") presented a certificate this Mac doesn't trust."
                    : "\(url.host ?? "The server") sent a different certificate from the one you trusted.")
                : Self.message(error)
        }
        if generation == current { busy = false }
    }

    /// Connects at launch, for development and end-to-end checks:
    /// `-KoreAutoConnectURL http://127.0.0.1:18298 -KoreAutoConnectTokenFile
    /// /path/to/token`. See `KoreAutoConnect` for what is accepted. Runs at
    /// most once per process and never after a manual disconnect.
    func autoConnectFromLaunchArguments(_ arguments: [String] = ProcessInfo.processInfo.arguments) async {
        guard !Self.autoConnectUsed, !connected, !busy else { return }
        guard let request = KoreAutoConnect.parse(arguments: arguments) else {
            // No launch flags: the Mac reopens the host used last, as Rex
            // does. iOS keeps its own hosts (`IOSHostStore`) and reconnects
            // them itself.
            #if os(macOS)
            Self.autoConnectUsed = true
            if let host = KoreHostDirectory.launchHost(hosts) { await connect(toHost: host.id) }
            #endif
            return
        }
        Self.autoConnectUsed = true
        do {
            let token = try await KoreAutoConnect.readToken(at: request.tokenFile)
            address = request.url.absoluteString
            self.token = token
            tlsPin = nil
            await connect()
        } catch {
            self.error = "Couldn’t connect at launch: \(error.localizedDescription)"
        }
    }

    /// Reads the session list and every session's view again.
    func refresh() async {
        guard let api else { return }
        let current = generation
        do {
            let list = try await api.sessions()
            guard generation == current else { return }
            applySessionList(list)
            for session in list.map(\.sessionID) { await readView(session) }
        } catch {
            guard generation == current else { return }
            self.error = Self.message(error)
        }
    }

    func disconnect() {
        let previousHostID = activeHostID
        tearDownConnection()
        closeTunnel()
        if let previousHostID { hostPool.disconnect(profileID: previousHostID) }
        activeHostID = nil; connectingHostID = nil; tlsPin = nil; relayHostID = nil
        token = ""; error = nil
        Self.autoConnectUsed = true
    }

    /// Drops the current connection: its reads, event stream and terminal
    /// stream. The address, token and tunnel stay.
    func tearDownConnection() {
        generation += 1; activeEndpoint = nil; api = nil; resources = nil; host = nil
        serverStatus = nil; serverVersion = nil; rosterNodeLabels = [:]
        sessionList = []; views = [:]
        pollTask?.cancel(); pollTask = nil
        terminalStream?.stop()
        terminalStream = nil
        terminalObservers.removeAll()
        livePanes.reset()
        telemetry.reset()
        terminalSizes = [:]
        #if os(iOS)
        visibleSizeReporters = [:]
        #endif
        pendingPrompt = nil
        lastOpenURL = nil
        mutedTabs.removeAll()
        unreadTabs.removeAll()
        focusBackStack.removeAll()
        focusForwardStack.removeAll()
        focusReverseCursor = nil
        canNavigateBack = false
        canNavigateForward = false
        undoCloseCount = 0
        undoBannerDismissTask?.cancel()
        undoBannerDismissTask = nil
        undoBanner = nil
        selectedSession = nil; selectedBlock = nil; connected = false; busy = false
    }

    /// Reads `session.view` of `session`; one read per session at a time,
    /// and one more after it when asked again meanwhile. A lower revision
    /// than the one held is ignored (PROTOCOL_V2.md, `session_view_changed`).
    private func readView(_ session: String) async {
        guard let api else { return }
        guard !viewReads.contains(session) else { viewRereads.insert(session); return }
        viewReads.insert(session)
        let current = generation
        defer { if generation == current { viewReads.remove(session) } }
        repeat {
            viewRereads.remove(session)
            do {
                let view = try await api.view(session: session)
                guard generation == current else { return }
                apply(view)
            } catch KoreAPIError.server(status: 404, _) {
                guard generation == current else { return }
                views[session] = nil
                sessionList.removeAll { $0.sessionID == session }
                reconcileSelection()
                return
            } catch {
                return
            }
        } while viewRereads.contains(session) && generation == current
    }

    private func apply(_ view: KoreSessionView) {
        if let held = views[view.sessionID], held.revision > view.revision { return }
        if views[view.sessionID] != view { views[view.sessionID] = view }
        if let index = sessionList.firstIndex(where: { $0.sessionID == view.sessionID }),
           sessionList[index].label != view.label, !view.label.isEmpty {
            sessionList[index].label = view.label
        }
        reconcileSelection()
    }

    private func applySessionList(_ list: [KoreSessionSummary]) {
        guard list != sessionList else { return }
        sessionList = list
        let known = Set(list.map(\.sessionID))
        views = views.filter { known.contains($0.key) }
        reconcileSelection()
    }

    /// Events say what changed: re-read the views they touch and the
    /// session list when it moved.
    private func handle(_ events: [KoreControlEvent]) {
        var reread: Set<String> = []
        var listChanged = events.isEmpty
        for event in events {
            switch event.type {
            case "session_created", "session_destroyed", "session_moved":
                listChanged = true
                if let id = event.sessionID, event.type == "session_created" { reread.insert(id) }
            default:
                if event.affectsLayout, let id = event.sessionID { reread.insert(id) }
            }
        }
        if listChanged || !reread.isEmpty {
            Task { [weak self] in
                guard let self else { return }
                if listChanged, let list = try? await self.api?.sessions() { self.applySessionList(list) }
                let targets = listChanged ? Set(self.sessions) : reread
                for session in targets { await self.readView(session) }
            }
        }
    }

    private func startPolling() {
        pollTask?.cancel()
        let fallbackInterval = Self.pollInterval
        let healthyInterval = Self.healthyPollInterval
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                let delay = (self?.livePanes.terminalState == .open) ? healthyInterval : fallbackInterval
                try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
                guard !Task.isCancelled, let self, self.connected else { return }
                await self.refresh()
            }
        }
    }

    // MARK: Selection

    private var currentFocusPlace: FocusPlace? {
        guard let sessionID = selectedSession,
              let windowID = view(sessionID)?.activeWindowID,
              let blockID = selectedBlock else { return nil }
        return FocusPlace(sessionID: sessionID, windowID: windowID, blockID: blockID)
    }

    private func recordFocusTransition(from previous: FocusPlace?) {
        guard !isNavigatingFocusHistory else { return }
        focusReverseCursor = nil
        if let previous, previous != currentFocusPlace {
            if focusBackStack.last != previous {
                focusBackStack.append(previous)
                if focusBackStack.count > 128 { focusBackStack.removeFirst(focusBackStack.count - 128) }
            }
            focusForwardStack.removeAll()
            updateFocusNavigationFlags()
        }
    }

    private func updateFocusNavigationFlags() {
        canNavigateBack = !focusBackStack.isEmpty
        canNavigateForward = !focusForwardStack.isEmpty
    }

    /// Shows `session` in the window, at its active window.
    func select(session: String) {
        let targetBlock = view(session)?.activeWindow?.focusedBlockID ?? view(session)?.activeWindow?.blockIDs.first
        guard selectedSession != session || selectedBlock != targetBlock else { return }
        let previous = currentFocusPlace
        selectedSession = session
        selectedBlock = targetBlock
        recordFocusTransition(from: previous)
        synchronizeTerminalStream()
    }

    /// Shows tab `tab` and makes it the session's active window
    /// (`session.focus_window`: focus is shared session state).
    func select(tab: KoreTabRef) {
        let targetBlock = window(tab)?.focusedBlockID ?? window(tab)?.blockIDs.first
        let alreadyActive = selectedSession == tab.sessionID
            && views[tab.sessionID]?.activeWindowID == tab.windowID
            && selectedBlock == targetBlock
            && !unreadTabs.contains(tab)
        guard !alreadyActive else { return }
        let previous = currentFocusPlace
        unreadTabs.remove(tab)
        selectedSession = tab.sessionID
        if var view = views[tab.sessionID], view.activeWindowID != tab.windowID {
            view.activeWindowID = tab.windowID
            views[tab.sessionID] = view
            mutate(tab.sessionID) { try await $0.focus(session: tab.sessionID, window: tab.windowID) }
        }
        selectedBlock = targetBlock
        recordFocusTransition(from: previous)
        synchronizeTerminalStream()
    }

    /// Focuses pane `block` (`session.focus_block`), which also makes its
    /// window the active one.
    func select(block: String) {
        guard selectedBlock != block else { return }
        let previous = currentFocusPlace
        selectedBlock = block
        if let info = self.block(block) {
            selectedSession = info.sessionID
            if var view = views[info.sessionID] {
                view.activeWindowID = info.windowID
                if let index = view.windows.firstIndex(where: { $0.windowID == info.windowID }) {
                    view.windows[index].focusedBlockID = block
                }
                views[info.sessionID] = view
            }
            mutate(info.sessionID) { try await $0.focus(session: info.sessionID, block: block) }
        }
        recordFocusTransition(from: previous)
        synchronizeTerminalStream()
    }

    /// Navigates back in focus history using `focus_history.reverse` (falling back
    /// to the local back stack when the daemon has no cursor or is REST-only).
    func navigateFocusBack() async {
        let before = currentFocusPlace
        var serverTarget: FocusPlace?
        if let terminalStream {
            var payload: [String: KoreJSONValue] = [:]
            if let cursor = focusReverseCursor { payload["cursor"] = .number(Double(cursor)) }
            if let response = try? await terminalStream.callControl(method: "focus_history.reverse", payload: payload),
               let data = response.payload,
               let result = try? JSONDecoder().decode(KoreFocusHistoryReverseResult.self, from: data),
               result.reversed,
               let sid = result.sessionID, let wid = result.windowID, let bid = result.blockID {
                focusReverseCursor = result.cursor
                serverTarget = FocusPlace(sessionID: sid, windowID: wid, blockID: bid)
            }
        } else if let api,
                  let result = try? await api.reverseFocusHistory(cursor: focusReverseCursor),
                  result.reversed,
                  let sid = result.sessionID, let wid = result.windowID, let bid = result.blockID {
            focusReverseCursor = result.cursor
            serverTarget = FocusPlace(sessionID: sid, windowID: wid, blockID: bid)
        }

        let target: FocusPlace?
        if let serverTarget, block(serverTarget.blockID) != nil {
            if let idx = focusBackStack.lastIndex(of: serverTarget) {
                focusBackStack.remove(at: idx)
            }
            target = serverTarget
        } else {
            var popped: FocusPlace?
            while let candidate = focusBackStack.popLast() {
                if candidate != before, block(candidate.blockID) != nil {
                    popped = candidate
                    break
                }
            }
            target = popped
        }

        guard let target else {
            updateFocusNavigationFlags()
            return
        }
        if let before, before != target {
            focusForwardStack.append(before)
        }
        isNavigatingFocusHistory = true
        defer {
            isNavigatingFocusHistory = false
            updateFocusNavigationFlags()
        }
        select(block: target.blockID)
    }

    /// Navigates forward in the per-window focus history stack.
    func navigateFocusForward() {
        let before = currentFocusPlace
        var next: FocusPlace?
        while let candidate = focusForwardStack.popLast() {
            if candidate != before, block(candidate.blockID) != nil {
                next = candidate
                break
            }
        }
        guard let next else {
            updateFocusNavigationFlags()
            return
        }
        if let before, before != next {
            focusBackStack.append(before)
        }
        focusReverseCursor = nil
        isNavigatingFocusHistory = true
        defer {
            isNavigatingFocusHistory = false
            updateFocusNavigationFlags()
        }
        select(block: next.blockID)
    }

    // MARK: Mutations (PROTOCOL_V2.md, `POST /api/v2/call/<method>`)

    /// Runs one call for `session`, shows its error, then reads the view.
    private func mutate(_ session: String?, refreshList: Bool = false,
                        _ body: @escaping (KoreObjectAPI) async throws -> Void) {
        guard let api else { return }
        let current = generation
        Task { [weak self] in
            do { try await body(api) } catch {
                guard let self, self.generation == current else { return }
                self.error = Self.message(error)
            }
            guard let self, self.generation == current else { return }
            if refreshList, let list = try? await api.sessions() { self.applySessionList(list) }
            if let session { await self.readView(session) }
        }
    }

    /// `pane.split`: a new shell beside `id`; Rex's right/left/down/up.
    func split(block id: String, direction: String) async {
        let (axis, side): (KoreSplitDirection, KoreSplitSide) = switch direction {
        case "left": (.horizontal, .before)
        case "down": (.vertical, .after)
        case "up": (.vertical, .before)
        default: (.horizontal, .after)
        }
        _ = await splitBlock(id, direction: axis, side: side, flavor: .terminal)
    }

    /// Creates a new Tab (Window) containing a single polymorphic panel (`terminal`, `file`, `browser`, extensible).
    @discardableResult
    func createTab(
        in sessionID: String? = nil,
        flavor: KorePanelKind,
        panelConfig: [String: KoreJSONValue]? = nil,
        label: String? = nil
    ) async -> Bool {
        guard let api else { return false }
        let targetSession: String
        if let explicit = sessionID ?? selectedSession ?? sessions.first {
            targetSession = explicit
        } else {
            let spec = KoreLayoutSpec.panel(kind: flavor, label: label, panelConfig: panelConfig)
            do {
                let id = try await api.createSession(layout: spec)
                if let list = try? await api.sessions() { applySessionList(list) }
                await readView(id)
                select(session: id)
                return true
            } catch {
                await newSession()
                guard let fallbackSession = selectedSession ?? sessions.first else { return false }
                targetSession = fallbackSession
            }
        }

        let spec = KoreLayoutSpec.panel(kind: flavor, label: label, panelConfig: panelConfig)
        do {
            try await api.newWindow(session: targetSession, layout: spec, label: label)
            await readView(targetSession)
            selectedSession = targetSession
            selectedBlock = selectedWindow?.focusedBlockID ?? selectedWindow?.blockIDs.first
            synchronizeTerminalStream()
            return true
        } catch {
            if flavor != .terminal {
                return insertLocalFallbackTab(in: targetSession, flavor: flavor, panelConfig: panelConfig, label: label)
            }
            self.error = Self.message(error)
            return false
        }
    }

    /// Splits `anchorID` (or the focused pane) into a polymorphic panel (`terminal`, `file`, `browser`, extensible).
    @discardableResult
    func splitBlock(
        _ anchorID: String? = nil,
        direction: KoreSplitDirection,
        side: KoreSplitSide = .after,
        flavor: KorePanelKind,
        panelConfig: [String: KoreJSONValue]? = nil,
        label: String? = nil
    ) async -> Bool {
        guard let api else { return false }
        guard let targetID = anchorID ?? selectedBlock ?? selectedWindow?.blockIDs.first,
              let info = block(targetID) else {
            return await createTab(flavor: flavor, panelConfig: panelConfig, label: label)
        }
        let spec = KoreLayoutSpec.panel(kind: flavor, label: label, panelConfig: panelConfig)
        // If anchor itself is a client-local fallback panel, split locally.
        if targetID.hasPrefix("local-panel-") {
            return insertLocalFallbackSplit(
                sessionID: info.sessionID,
                windowID: info.windowID,
                anchorID: targetID,
                direction: direction,
                side: side,
                flavor: flavor,
                panelConfig: panelConfig,
                label: label
            )
        }
        do {
            let created = try await api.newSplit(
                session: info.sessionID,
                anchor: targetID,
                direction: direction,
                side: side,
                layout: spec
            )
            await readView(info.sessionID)
            if let created {
                selectedSession = info.sessionID
                selectedBlock = created
                synchronizeTerminalStream()
            }
            return true
        } catch {
            if flavor != .terminal {
                return insertLocalFallbackSplit(
                    sessionID: info.sessionID,
                    windowID: info.windowID,
                    anchorID: targetID,
                    direction: direction,
                    side: side,
                    flavor: flavor,
                    panelConfig: panelConfig,
                    label: label
                )
            }
            self.error = Self.message(error)
            return false
        }
    }

    /// Creates a floating layer panel of any polymorphic flavor (`terminal`, `file`, `browser`, extensible).
    @discardableResult
    func createFloatingPanel(
        flavor: KorePanelKind,
        panelConfig: [String: KoreJSONValue]? = nil,
        label: String? = nil
    ) async -> Bool {
        guard let api, let session = selectedSession ?? sessions.first else {
            return await createTab(flavor: flavor, panelConfig: panelConfig, label: label)
        }
        let spec = KoreLayoutSpec.panel(kind: flavor, label: label, panelConfig: panelConfig)
        let bounds = KoreRect(x: 0.14, y: 0.12, w: 0.72, h: 0.74)
        do {
            let result = try await api.newLayer(
                session: session,
                bounds: bounds,
                layout: spec,
                focus: true,
                window: selectedWindow?.windowID
            )
            await readView(session)
            if let first = result.blockIDs.first {
                selectedBlock = first
                synchronizeTerminalStream()
            }
            return true
        } catch {
            if flavor != .terminal, let winID = selectedWindow?.windowID {
                return insertLocalFallbackFloating(
                    sessionID: session,
                    windowID: winID,
                    bounds: bounds,
                    flavor: flavor,
                    panelConfig: panelConfig,
                    label: label
                )
            }
            self.error = Self.message(error)
            return false
        }
    }

    /// Optimistically updates a panel block's `panel_config` (`<16ms` local update) and syncs via `session.set_block_config`.
    func updateBlockConfig(_ blockID: String, config: [String: KoreJSONValue]) async {
        guard let info = block(blockID) else { return }
        if var view = views[info.sessionID],
           let wIdx = view.windows.firstIndex(where: { $0.windowID == info.windowID }) {
            for lIdx in view.windows[wIdx].layers.indices {
                if let bIdx = view.windows[wIdx].layers[lIdx].blocks.firstIndex(where: { $0.blockID == blockID }) {
                    var merged = view.windows[wIdx].layers[lIdx].blocks[bIdx].panelConfig ?? [:]
                    for (k, v) in config { merged[k] = v }
                    view.windows[wIdx].layers[lIdx].blocks[bIdx].panelConfig = merged
                }
            }
            views[info.sessionID] = view
        }
        guard !blockID.hasPrefix("local-panel-"), let api else { return }
        try? await api.setBlockConfig(session: info.sessionID, block: blockID, config: config)
    }

    private func defaultPanelLabel(for flavor: KorePanelKind, config: [String: KoreJSONValue]?) -> String {
        switch flavor {
        case .file:
            if case .string(let path) = config?["path"], !path.isEmpty {
                return path == "~" ? "Files ~" : (path as NSString).lastPathComponent
            }
            return "Files"
        case .browser:
            if case .string(let url) = config?["url"], !url.isEmpty {
                return URL(string: url)?.host ?? url
            }
            return "Browser"
        case .terminal:
            return "Terminal"
        case .custom(let raw):
            return raw
        }
    }

    private func insertLocalFallbackTab(
        in sessionID: String,
        flavor: KorePanelKind,
        panelConfig: [String: KoreJSONValue]?,
        label: String?
    ) -> Bool {
        guard var view = views[sessionID] else { return false }
        let bid = "local-panel-\(UUID().uuidString.prefix(8))"
        let wid = "local-win-\(UUID().uuidString.prefix(8))"
        let lid = "local-layer-\(UUID().uuidString.prefix(8))"
        let resolvedLabel = label?.isEmpty == false ? label! : defaultPanelLabel(for: flavor, config: panelConfig)
        let blockView = KoreBlockView(
            blockID: bid,
            label: resolvedLabel,
            flavor: flavor.flavorString,
            hostID: host?.hostID ?? "",
            panelConfig: panelConfig
        )
        let unit = KoreRect(x: 0, y: 0, w: 1, h: 1)
        let layer = KoreLayerView(
            layerID: lid,
            kind: .tiled,
            bounds: unit,
            layout: KoreViewLayoutNode(rect: unit, blockID: bid),
            blocks: [blockView],
            state: nil
        )
        let win = KoreWindowView(windowID: wid, label: resolvedLabel, focusedBlockID: bid, layers: [layer])
        view.windows.append(win)
        view.activeWindowID = wid
        views[sessionID] = view
        selectedSession = sessionID
        selectedBlock = bid
        return true
    }

    private func insertLocalFallbackSplit(
        sessionID: String,
        windowID: String,
        anchorID: String,
        direction: KoreSplitDirection,
        side: KoreSplitSide,
        flavor: KorePanelKind,
        panelConfig: [String: KoreJSONValue]?,
        label: String?
    ) -> Bool {
        guard var view = views[sessionID],
              let wIdx = view.windows.firstIndex(where: { $0.windowID == windowID }),
              let lIdx = view.windows[wIdx].layers.firstIndex(where: { $0.blocks.contains(where: { $0.blockID == anchorID }) }),
              let existingLayout = view.windows[wIdx].layers[lIdx].layout else {
            return insertLocalFallbackTab(in: sessionID, flavor: flavor, panelConfig: panelConfig, label: label)
        }
        let bid = "local-panel-\(UUID().uuidString.prefix(8))"
        let resolvedLabel = label?.isEmpty == false ? label! : defaultPanelLabel(for: flavor, config: panelConfig)
        let blockView = KoreBlockView(
            blockID: bid,
            label: resolvedLabel,
            flavor: flavor.flavorString,
            hostID: host?.hostID ?? "",
            panelConfig: panelConfig
        )
        let newLeaf = KoreViewLayoutNode(rect: KoreRect(x: 0, y: 0, w: 1, h: 1), blockID: bid)
        let splitID = "local-split-\(UUID().uuidString.prefix(8))"
        let updated = Self.insertingLeaf(
            newLeaf,
            beside: anchorID,
            direction: direction,
            side: side,
            splitID: splitID,
            in: existingLayout
        )
        let bounds = view.windows[wIdx].layers[lIdx].bounds
        view.windows[wIdx].layers[lIdx].layout = Self.reboundLayout(updated, to: bounds)
        view.windows[wIdx].layers[lIdx].blocks.append(blockView)
        view.windows[wIdx].focusedBlockID = bid
        views[sessionID] = view
        selectedSession = sessionID
        selectedBlock = bid
        return true
    }

    private func insertLocalFallbackFloating(
        sessionID: String,
        windowID: String,
        bounds: KoreRect,
        flavor: KorePanelKind,
        panelConfig: [String: KoreJSONValue]?,
        label: String?
    ) -> Bool {
        guard var view = views[sessionID],
              let wIdx = view.windows.firstIndex(where: { $0.windowID == windowID }) else { return false }
        let bid = "local-panel-\(UUID().uuidString.prefix(8))"
        let lid = "local-layer-\(UUID().uuidString.prefix(8))"
        let resolvedLabel = label?.isEmpty == false ? label! : defaultPanelLabel(for: flavor, config: panelConfig)
        let blockView = KoreBlockView(
            blockID: bid,
            label: resolvedLabel,
            flavor: flavor.flavorString,
            hostID: host?.hostID ?? "",
            panelConfig: panelConfig
        )
        let layer = KoreLayerView(
            layerID: lid,
            kind: .floating,
            bounds: bounds,
            layout: KoreViewLayoutNode(rect: bounds, blockID: bid),
            blocks: [blockView],
            state: nil
        )
        view.windows[wIdx].layers.append(layer)
        view.windows[wIdx].focusedBlockID = bid
        views[sessionID] = view
        selectedSession = sessionID
        selectedBlock = bid
        return true
    }

    private static func insertingLeaf(
        _ leaf: KoreViewLayoutNode,
        beside anchorID: String,
        direction: KoreSplitDirection,
        side: KoreSplitSide,
        splitID: String,
        in node: KoreViewLayoutNode
    ) -> KoreViewLayoutNode {
        if node.blockID == anchorID {
            let before = side == .before ? leaf : node
            let after = side == .before ? node : leaf
            return KoreViewLayoutNode(
                rect: node.rect,
                split: KoreViewSplit(splitID: splitID, direction: direction, ratio: 0.5, before: before, after: after)
            )
        }
        guard var split = node.split else { return node }
        split.before = insertingLeaf(leaf, beside: anchorID, direction: direction, side: side, splitID: splitID, in: split.before)
        split.after = insertingLeaf(leaf, beside: anchorID, direction: direction, side: side, splitID: splitID, in: split.after)
        return KoreViewLayoutNode(rect: node.rect, split: split)
    }

    func closeBlock(_ id: String) async {
        guard let api, let info = block(id) else { return }
        let closedLabel = !info.title.isEmpty ? info.title : (!info.label.isEmpty ? info.label : id)
        // Optimistically remove block locally (<16ms UI feedback) with rollback on RPC error.
        let snapshotView = views[info.sessionID]
        let snapshotSelectedBlock = selectedBlock
        if var view = snapshotView,
           let wIdx = view.windows.firstIndex(where: { $0.windowID == info.windowID }) {
            for lIdx in view.windows[wIdx].layers.indices {
                view.windows[wIdx].layers[lIdx].blocks.removeAll { $0.blockID == id }
                if let layout = view.windows[wIdx].layers[lIdx].layout {
                    let bounds = view.windows[wIdx].layers[lIdx].bounds
                    view.windows[wIdx].layers[lIdx].layout = Self.removingBlock(id, from: layout).map {
                        Self.reboundLayout($0, to: bounds)
                    }
                }
            }
            view.windows[wIdx].layers.removeAll { $0.kind == .floating && $0.blocks.isEmpty }
            if view.windows[wIdx].zoomedBlockID == id { view.windows[wIdx].zoomedBlockID = nil }
            if view.windows[wIdx].tiledZoomedBlockID == id { view.windows[wIdx].tiledZoomedBlockID = nil }
            if view.windows[wIdx].focusedBlockID == id {
                view.windows[wIdx].focusedBlockID = view.windows[wIdx].blockIDs.first
            }
            views[info.sessionID] = view
            if selectedBlock == id {
                selectedBlock = view.windows[wIdx].focusedBlockID ?? view.windows[wIdx].blockIDs.first
            }
            synchronizeTerminalStream()
        }
        undoCloseCount += 1
        showUndoBanner(label: closedLabel)

        if id.hasPrefix("local-panel-") {
            return
        }
        do {
            if let stream = terminalStream,
               (try? await stream.callControl(method: "block.close",
                                              payload: ["session_id": .string(info.sessionID),
                                                        "block_id": .string(id),
                                                        "undoable": .bool(true)])) != nil {
                // Confirmed via WS control plane
            } else {
                try await api.closeBlock(session: info.sessionID, block: id, undoable: true)
            }
        } catch {
            // Rollback optimistic removal on error.
            if let snapshotView { views[info.sessionID] = snapshotView }
            selectedBlock = snapshotSelectedBlock
            undoCloseCount = max(0, undoCloseCount - 1)
            dismissUndoBanner()
            self.error = Self.message(error)
        }
        await readView(info.sessionID)
    }

    /// `session.zoom_block`, toggling the pane's zoom optimistically (<16ms).
    func zoom(block id: String?) async {
        guard let api, let id, let info = block(id) else { return }
        let snapshotView = views[info.sessionID]
        if var view = snapshotView,
           let wIdx = view.windows.firstIndex(where: { $0.windowID == info.windowID }) {
            let currentlyZoomed = (view.windows[wIdx].zoomedBlockID == id || view.windows[wIdx].tiledZoomedBlockID == id)
            if currentlyZoomed {
                if view.windows[wIdx].zoomedBlockID == id { view.windows[wIdx].zoomedBlockID = nil }
                if view.windows[wIdx].tiledZoomedBlockID == id { view.windows[wIdx].tiledZoomedBlockID = nil }
            } else {
                view.windows[wIdx].zoomedBlockID = id
                if info.layerKind == .tiled {
                    view.windows[wIdx].tiledZoomedBlockID = id
                }
            }
            views[info.sessionID] = view
        }
        do {
            try await api.zoom(session: info.sessionID, block: id)
        } catch {
            if let snapshotView { views[info.sessionID] = snapshotView }
            self.error = Self.message(error)
        }
        await readView(info.sessionID)
    }

    /// Returns the floating layer containing `blockID`, if any.
    func floatingLayer(containing blockID: String) -> (sessionID: String, layer: KoreLayerView)? {
        for (sessionID, view) in views {
            for window in view.windows {
                if let layer = window.layers.first(where: { $0.kind == .floating && $0.layout?.contains(blockID) == true }) {
                    return (sessionID, layer)
                }
            }
        }
        return nil
    }

    /// `session.float_block`: Rex floats a pane in a centred layer (optimistic <16ms).
    func float(block id: String) async {
        guard let api, let info = block(id) else { return }
        let floatBounds = KoreRect(x: 0.2, y: 0.15, w: 0.6, h: 0.65)
        let snapshotView = views[info.sessionID]
        if var view = snapshotView,
           let wIdx = view.windows.firstIndex(where: { $0.windowID == info.windowID }),
           let srcLIdx = view.windows[wIdx].layers.firstIndex(where: { $0.blocks.contains(where: { $0.blockID == id }) }),
           let blockObj = view.windows[wIdx].layers[srcLIdx].blocks.first(where: { $0.blockID == id }) {
            view.windows[wIdx].layers[srcLIdx].blocks.removeAll { $0.blockID == id }
            if let layout = view.windows[wIdx].layers[srcLIdx].layout {
                let bounds = view.windows[wIdx].layers[srcLIdx].bounds
                view.windows[wIdx].layers[srcLIdx].layout = Self.removingBlock(id, from: layout).map {
                    Self.reboundLayout($0, to: bounds)
                }
            }
            let newLayer = KoreLayerView(
                layerID: "optimistic-float-\(id)",
                kind: .floating,
                bounds: floatBounds,
                layout: KoreViewLayoutNode(rect: floatBounds, blockID: id),
                blocks: [blockObj],
                state: nil
            )
            view.windows[wIdx].layers.append(newLayer)
            view.windows[wIdx].focusedBlockID = id
            views[info.sessionID] = view
        }
        do {
            try await api.floatBlock(session: info.sessionID, block: id, bounds: floatBounds)
        } catch {
            if let snapshotView { views[info.sessionID] = snapshotView }
            self.error = Self.message(error)
        }
        await readView(info.sessionID)
    }

    /// `session.unfloat_block`: docks a floating pane back into the tiled layout (optimistic <16ms).
    func unfloat(block id: String) async {
        guard let api, let info = block(id) else { return }
        let snapshotView = views[info.sessionID]
        if var view = snapshotView,
           let wIdx = view.windows.firstIndex(where: { $0.windowID == info.windowID }),
           let floatIdx = view.windows[wIdx].layers.firstIndex(where: { $0.kind == .floating && $0.blocks.contains(where: { $0.blockID == id }) }),
           let blockObj = view.windows[wIdx].layers[floatIdx].blocks.first(where: { $0.blockID == id }) {
            view.windows[wIdx].layers[floatIdx].blocks.removeAll { $0.blockID == id }
            if view.windows[wIdx].layers[floatIdx].blocks.isEmpty {
                view.windows[wIdx].layers.remove(at: floatIdx)
            } else if let layout = view.windows[wIdx].layers[floatIdx].layout {
                let b = view.windows[wIdx].layers[floatIdx].bounds
                view.windows[wIdx].layers[floatIdx].layout = Self.removingBlock(id, from: layout).map { Self.reboundLayout($0, to: b) }
            }
            if let tiledIdx = view.windows[wIdx].layers.firstIndex(where: { $0.kind == .tiled }) {
                view.windows[wIdx].layers[tiledIdx].blocks.append(blockObj)
                let newLeaf = KoreViewLayoutNode(rect: .full, blockID: id)
                if let existing = view.windows[wIdx].layers[tiledIdx].layout {
                    let combined = KoreViewLayoutNode(
                        rect: .full,
                        split: KoreViewSplit(splitID: "optimistic-dock-\(id)", direction: .horizontal, ratio: 0.5, before: existing, after: newLeaf)
                    )
                    view.windows[wIdx].layers[tiledIdx].layout = Self.reboundLayout(combined, to: .full)
                } else {
                    view.windows[wIdx].layers[tiledIdx].layout = newLeaf
                }
            }
            views[info.sessionID] = view
        }
        do {
            try await api.unfloatBlock(session: info.sessionID, block: id)
        } catch KoreAPIError.server(status: 404, _), KoreAPIError.server(status: 400, _) {
            let window = snapshotView?.windows.first { $0.windowID == info.windowID }
            if let tiledAnchor = window?.layers.first(where: { $0.kind == .tiled })?.layout?.blockIDs.first {
                do {
                    try await api.moveBlock(session: info.sessionID, block: id, anchor: tiledAnchor,
                                            direction: .horizontal, side: .after)
                } catch {
                    if let snapshotView { views[info.sessionID] = snapshotView }
                    self.error = Self.message(error)
                }
            }
        } catch {
            if let snapshotView { views[info.sessionID] = snapshotView }
            self.error = Self.message(error)
        }
        await readView(info.sessionID)
    }

    /// Toggles float/dock state for `block`.
    func toggleFloat(block id: String) async {
        guard let info = block(id) else { return }
        if info.layerKind == .floating {
            await unfloat(block: id)
        } else {
            await float(block: id)
        }
    }

    /// `session.new_layer`: opens a new floating shell pane in the active window.
    func newFloatingLayer(bounds: KoreRect = KoreRect(x: 0.18, y: 0.14, w: 0.64, h: 0.68)) async {
        guard let api, let session = selectedSession else { return }
        do {
            let result = try await api.newLayer(session: session, bounds: bounds, layout: .shell,
                                                focus: true, window: selectedWindow?.windowID)
            await readView(session)
            if let created = result.blockIDs.first {
                select(block: created)
            }
        } catch {
            self.error = Self.message(error)
        }
    }

    /// `session.resize_layer`: moves or resizes a floating layer.
    func setLayerBounds(session: String, layer layerID: String, bounds: KoreRect) async {
        guard let api else { return }
        let clamped = KoreRect(
            x: min(max(0, bounds.x), 1 - min(max(0.12, bounds.w), 1)),
            y: min(max(0, bounds.y), 1 - min(max(0.10, bounds.h), 1)),
            w: min(max(0.12, bounds.w), 1),
            h: min(max(0.10, bounds.h), 1)
        )
        // Optimistically update local view so interactive drags stay silky smooth.
        if var view = views[session] {
            for wIdx in view.windows.indices {
                if let lIdx = view.windows[wIdx].layers.firstIndex(where: { $0.layerID == layerID }) {
                    view.windows[wIdx].layers[lIdx].bounds = clamped
                    if let layout = view.windows[wIdx].layers[lIdx].layout {
                        view.windows[wIdx].layers[lIdx].layout = Self.reboundLayout(layout, to: clamped)
                    }
                }
            }
            views[session] = view
        }
        do {
            try await api.setLayerBounds(session: session, layer: layerID, bounds: clamped)
        } catch {
            self.error = Self.message(error)
        }
        await readView(session)
    }

    nonisolated static func reboundLayout(_ node: KoreViewLayoutNode, to rect: KoreRect) -> KoreViewLayoutNode {
        var node = node
        node.rect = rect
        guard var split = node.split else { return node }
        let (before, after) = rect.split(split.direction, ratio: split.ratio)
        split.before = reboundLayout(split.before, to: before)
        split.after = reboundLayout(split.after, to: after)
        node.split = split
        return node
    }

    /// Optimistically removes `blockID` from a layout tree, collapsing its parent split.
    nonisolated static func removingBlock(_ blockID: String, from node: KoreViewLayoutNode) -> KoreViewLayoutNode? {
        if node.blockID == blockID { return nil }
        guard var split = node.split else { return node }
        let before = removingBlock(blockID, from: split.before)
        let after = removingBlock(blockID, from: split.after)
        switch (before, after) {
        case (nil, nil): return nil
        case (let b?, nil): return b
        case (nil, let a?): return a
        case (let b?, let a?):
            var copy = node
            split.before = b
            split.after = a
            copy.split = split
            return copy
        }
    }

    /// Optimistically updates split `splitID`'s ratio inside a layout tree.
    nonisolated static func updatingSplitRatio(_ splitID: String, ratio: Double, in node: KoreViewLayoutNode) -> KoreViewLayoutNode {
        guard var split = node.split else { return node }
        var copy = node
        if split.splitID == splitID {
            split.ratio = ratio
        } else {
            split.before = updatingSplitRatio(splitID, ratio: ratio, in: split.before)
            split.after = updatingSplitRatio(splitID, ratio: ratio, in: split.after)
        }
        copy.split = split
        return copy
    }

    /// `session.raise_layer`: brings a floating layer to the front (optimistic <16ms).
    func raiseLayer(session: String, layer layerID: String) async {
        guard let api else { return }
        let snapshotView = views[session]
        if var view = snapshotView {
            for wIdx in view.windows.indices {
                if let lIdx = view.windows[wIdx].layers.firstIndex(where: { $0.layerID == layerID }) {
                    let layer = view.windows[wIdx].layers.remove(at: lIdx)
                    view.windows[wIdx].layers.append(layer)
                }
            }
            views[session] = view
        }
        do {
            try await api.raiseLayer(session: session, layer: layerID)
        } catch {
            if let snapshotView { views[session] = snapshotView }
            self.error = Self.message(error)
        }
        await readView(session)
    }

    /// `session.lower_layer`: sends a floating layer behind other floating layers (optimistic <16ms).
    func lowerLayer(session: String, layer layerID: String) async {
        guard let api else { return }
        let snapshotView = views[session]
        if var view = snapshotView {
            for wIdx in view.windows.indices {
                if let lIdx = view.windows[wIdx].layers.firstIndex(where: { $0.layerID == layerID }) {
                    let layer = view.windows[wIdx].layers.remove(at: lIdx)
                    let insertIdx = view.windows[wIdx].layers.firstIndex(where: { $0.kind == .floating }) ?? view.windows[wIdx].layers.count
                    view.windows[wIdx].layers.insert(layer, at: insertIdx)
                }
            }
            views[session] = view
        }
        do {
            try await api.lowerLayer(session: session, layer: layerID)
        } catch {
            if let snapshotView { views[session] = snapshotView }
            self.error = Self.message(error)
        }
        await readView(session)
    }

    /// `session.set_layer_state`: minimizes or restores a floating layer (optimistic <16ms).
    func setLayerState(session: String, layer layerID: String, state: KoreLayerState, focus: Bool = false) async {
        guard let api else { return }
        let snapshotView = views[session]
        if var view = snapshotView {
            for wIdx in view.windows.indices {
                if let lIdx = view.windows[wIdx].layers.firstIndex(where: { $0.layerID == layerID }) {
                    view.windows[wIdx].layers[lIdx].state = (state == .minimized) ? .minimized : nil
                    if focus, let firstBlock = view.windows[wIdx].layers[lIdx].blocks.first?.blockID {
                        view.windows[wIdx].focusedBlockID = firstBlock
                        selectedBlock = firstBlock
                    }
                }
            }
            views[session] = view
        }
        do {
            try await api.setLayerState(session: session, layer: layerID, state: state, focus: focus)
        } catch {
            if let snapshotView { views[session] = snapshotView }
            self.error = Self.message(error)
        }
        await readView(session)
    }

    /// Minimizes the focused floating layer, or restores the most recently
    /// minimized floating layer when no floating layer is focused.
    func toggleMinimizeFloating(block id: String?) async {
        guard let session = selectedSession, let window = selectedWindow else { return }
        if let id, let found = floatingLayer(containing: id), !found.layer.isMinimized {
            await setLayerState(session: found.sessionID, layer: found.layer.layerID, state: .minimized)
            return
        }
        if let minimized = window.layers.last(where: { $0.kind == .floating && $0.isMinimized }) {
            await setLayerState(session: session, layer: minimized.layerID, state: .normal, focus: true)
        } else if let topFloating = window.layers.last(where: { $0.kind == .floating && !$0.isMinimized }) {
            await setLayerState(session: session, layer: topFloating.layerID, state: .minimized)
        }
    }

    /// Minimizes every visible floating layer in the active window, or restores
    /// all minimized floating layers if none are currently visible.
    func toggleMinimizeAllFloating() async {
        guard let session = selectedSession, let window = selectedWindow else { return }
        let visible = window.layers.filter { $0.kind == .floating && !$0.isMinimized }
        if !visible.isEmpty {
            for layer in visible {
                await setLayerState(session: session, layer: layer.layerID, state: .minimized)
            }
        } else {
            let minimized = window.layers.filter { $0.kind == .floating && $0.isMinimized }
            for (idx, layer) in minimized.enumerated() {
                await setLayerState(session: session, layer: layer.layerID, state: .normal, focus: idx == minimized.count - 1)
            }
        }
    }

    /// Lowers the floating layer containing `id` (or the top-most visible floating layer).
    func lowerFloating(block id: String?) async {
        guard let session = selectedSession, let window = selectedWindow else { return }
        if let id, let found = floatingLayer(containing: id) {
            await lowerLayer(session: found.sessionID, layer: found.layer.layerID)
        } else if let top = window.layers.last(where: { $0.kind == .floating && !$0.isMinimized }) {
            await lowerLayer(session: session, layer: top.layerID)
        }
    }

    /// `client.undo_close`: reopens the last closed pane, tab, or session.
    @discardableResult
    func undoClose() async -> Bool {
        var result: KoreObjectUndoCloseResult?
        if let stream = terminalStream {
            do {
                let response = try await stream.callControl(method: "client.undo_close", payload: [:])
                if let data = response.payload {
                    result = try? JSONDecoder().decode(KoreObjectUndoCloseResult.self, from: data)
                }
            } catch {
                if let api {
                    do { result = try await api.undoClose() } catch { self.error = Self.message(error); return false }
                } else {
                    self.error = Self.message(error)
                    return false
                }
            }
        } else if let api {
            do {
                result = try await api.undoClose()
            } catch {
                self.error = Self.message(error)
                return false
            }
        } else {
            return false
        }
        undoCloseCount = max(0, undoCloseCount - 1)
        dismissUndoBanner()
        await refresh()
        if let blockID = result?.blockID, block(blockID) != nil {
            select(block: blockID)
        } else if let sessionID = result?.sessionID, let windowID = result?.windowID {
            select(tab: KoreTabRef(sessionID: sessionID, windowID: windowID))
        } else if let sessionID = result?.sessionID, sessions.contains(sessionID) {
            select(session: sessionID)
        }
        return true
    }

    func dismissUndoBanner() {
        undoBannerDismissTask?.cancel()
        undoBannerDismissTask = nil
        undoBanner = nil
    }

    private func showUndoBanner(label: String) {
        let trimmed = label.trimmingCharacters(in: .whitespacesAndNewlines)
        let banner = KoreUndoCloseBanner(label: trimmed.isEmpty ? ShellL10n.tr("pane.default_terminal") : trimmed)
        undoBanner = banner
        undoBannerDismissTask?.cancel()
        undoBannerDismissTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(12))
            guard !Task.isCancelled, let self, self.undoBanner?.id == banner.id else { return }
            self.undoBanner = nil
        }
    }

    // MARK: Pinned Projects & Quick Launch

    func pinProject(hostID: String, path: String, alias: String? = nil) {
        let norm = normalizeProjectPath(path)
        guard !norm.isEmpty else { return }
        let key = hostID.isEmpty ? (activeHostID ?? host?.hostID ?? "local") : hostID
        let entry = KorePinnedProject(hostID: key, path: norm, alias: alias)
        if !pinnedProjects.contains(where: { $0.id == entry.id }) {
            pinnedProjects.append(entry)
            persistPinnedProjects()
        }
    }

    func unpinProject(id: String) {
        pinnedProjects.removeAll { $0.id == id }
        persistPinnedProjects()
    }

    func recordRecentDirectory(_ path: String, hostID: String?) {
        let norm = normalizeProjectPath(path)
        guard !norm.isEmpty else { return }
        let key = (hostID?.isEmpty == false ? hostID! : nil) ?? activeHostID ?? host?.hostID ?? "local"
        var list = recentDirsByHost[key] ?? []
        list.removeAll { $0 == norm }
        list.insert(norm, at: 0)
        if list.count > 12 { list = Array(list.prefix(12)) }
        recentDirsByHost[key] = list
        if let data = try? JSONEncoder().encode(recentDirsByHost) {
            UserDefaults.standard.set(data, forKey: Self.recentDirsDefaultsKey)
        }
    }

    func recentWorkingDirectories(forHostID hostID: String? = nil) -> [String] {
        let key = (hostID?.isEmpty == false ? hostID! : nil) ?? activeHostID ?? host?.hostID ?? "local"
        var out: [String] = []
        var seen: Set<String> = []
        func add(_ raw: String?) {
            guard let raw else { return }
            let norm = normalizeProjectPath(raw)
            guard !norm.isEmpty, seen.insert(norm).inserted else { return }
            out.append(norm)
        }
        for d in recentDirsByHost[key] ?? [] { add(d) }
        for p in pinnedProjects where hostID == nil || p.hostID == key { add(p.path) }
        for bid in allPaneIDs {
            if let cwd = block(bid)?.cwd, !cwd.isEmpty { add(cwd) }
        }
        add("~")
        return Array(out.prefix(6))
    }

    private func persistPinnedProjects() {
        if let data = try? JSONEncoder().encode(pinnedProjects) {
            UserDefaults.standard.set(data, forKey: Self.pinnedProjectsDefaultsKey)
        }
    }

    func normalizeProjectPath(_ raw: String) -> String {
        var path = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if let url = URL(string: path), url.scheme == "file" { path = url.path }
        if path.count > 1, path.hasSuffix("/") { path.removeLast() }
        if path == "/root" || path.hasPrefix("/root/") {
            return "~" + path.dropFirst(5)
        }
        for prefix in ["/home/", "/Users/"] where path.hasPrefix(prefix) {
            let rest = path.dropFirst(prefix.count)
            guard let slash = rest.firstIndex(of: "/") else { return "~" }
            return "~" + rest[slash...]
        }
        return path
    }

    /// Launches a new terminal or coding agent (matching Web `NewTerminalPopover.tsx`) via
    /// `KoreObjectAPI` (`session.new_split`, `session.new_window`, or `session.create`).
    @discardableResult
    func launchTerminal(
        hostID: String? = nil,
        cwd: String? = nil,
        label: String? = nil,
        command: [String]? = nil,
        provider: String? = nil,
        split: String? = nil,
        asNewSession: Bool = false
    ) async -> Bool {
        // If targeting another saved host profile, switch connection first when needed.
        if let targetHostID = hostID, !targetHostID.isEmpty,
           targetHostID != activeHostID,
           hosts.contains(where: { $0.id == targetHostID }) {
            await connect(toHost: targetHostID)
        }
        guard let api else { return false }
        let trimmedCwd = cwd?.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveCwd = (trimmedCwd?.isEmpty == false) ? trimmedCwd : nil
        let trimmedLabel = label?.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveLabel = (trimmedLabel?.isEmpty == false) ? trimmedLabel : nil
        let daemonHost: String? = {
            guard let hostID, !hostID.isEmpty else { return nil }
            if hostID == activeHostID || hostID == host?.hostID { return nil }
            return hosts.first(where: { $0.id == hostID })?.hostID ?? hostID
        }()

        let spec = KoreLayoutSpec.shell(
            label: effectiveLabel,
            cwd: effectiveCwd,
            command: command,
            provider: provider,
            host: daemonHost
        )
        if let effectiveCwd {
            recordRecentDirectory(effectiveCwd, hostID: hostID)
        }

        do {
            if let split, let anchor = selectedBlock, let info = block(anchor) {
                let (axis, side): (KoreSplitDirection, KoreSplitSide) = switch split {
                case "left": (.horizontal, .before)
                case "down": (.vertical, .after)
                case "up": (.vertical, .before)
                default: (.horizontal, .after)
                }
                let created = try await api.newSplit(session: info.sessionID, anchor: anchor, direction: axis, side: side, layout: spec)
                await readView(info.sessionID)
                if let created {
                    select(block: created)
                }
                return true
            }

            if asNewSession || (selectedSession == nil && sessions.isEmpty) {
                let id = try await api.createSession(label: effectiveLabel, layout: spec)
                if let list = try? await api.sessions() { applySessionList(list) }
                await readView(id)
                select(session: id)
                return true
            }

            let targetSession = selectedSession ?? sessions.first!
            try await api.newWindow(session: targetSession, layout: spec, label: effectiveLabel)
            await readView(targetSession)
            selectedSession = targetSession
            if let latestWindow = views[targetSession]?.windows.last {
                select(tab: KoreTabRef(sessionID: targetSession, windowID: latestWindow.windowID))
            } else {
                selectedBlock = selectedWindow?.focusedBlockID
                synchronizeTerminalStream()
            }
            return true
        } catch {
            self.error = Self.message(error)
            return false
        }
    }

    /// Resets the terminal emulator locally and asks the daemon (`block.method("reset")`,
    /// falling back to RIS `\e c`) to reset the PTY's terminal state.
    func resetTerminal(block id: String) async {
        terminalStream?.resetLocalTerminal(blockID: id)
        guard let info = block(id) else { return }
        if let api {
            do {
                _ = try await api.callBlockMethod(session: info.sessionID, block: id, method: "reset")
                return
            } catch {
                // Fall back to RIS if daemon has no `reset` block method.
            }
        }
        sendTerminalInput(blockID: id, bytes: Data("\u{1B}c".utf8), sequenced: false)
    }

    /// Moves the divider of split `id` to `ratio` (the share of its first
    /// child) with `session.resize_pane`, naming a block on each side (optimistic <16ms).
    @discardableResult
    func resizeSplit(id: String, ratio: Double) async -> Bool {
        guard let api, let session = selectedSession, let window = selectedWindow else { return false }
        for (lIdx, layer) in window.layers.enumerated() {
            guard let root = layer.layout, let split = Self.split(id, in: root),
                  let before = split.before.blockIDs.last, let after = split.after.blockIDs.first else { continue }
            let snapshotView = views[session]
            if var view = snapshotView,
               let wIdx = view.windows.firstIndex(where: { $0.windowID == window.windowID }),
               lIdx < view.windows[wIdx].layers.count,
               let currentLayout = view.windows[wIdx].layers[lIdx].layout {
                let updated = Self.updatingSplitRatio(id, ratio: ratio, in: currentLayout)
                view.windows[wIdx].layers[lIdx].layout = Self.reboundLayout(updated, to: view.windows[wIdx].layers[lIdx].bounds)
                views[session] = view
            }
            do {
                try await api.resizePane(session: session, direction: split.direction, before: before, after: after, ratio: ratio)
                await readView(session)
                return true
            } catch {
                if let snapshotView { views[session] = snapshotView }
                self.error = Self.message(error)
                return false
            }
        }
        return false
    }

    static func split(_ id: String, in node: KoreViewLayoutNode) -> KoreViewSplit? {
        guard let split = node.split else { return nil }
        if split.splitID == id { return split }
        return self.split(id, in: split.before) ?? self.split(id, in: split.after)
    }

    /// `pane.move`: puts the block on the `direction` side of `target`.
    func moveBlock(_ id: String, beside target: String, direction: String) async {
        guard let api, let info = block(id) else { return }
        let (axis, side): (KoreSplitDirection, KoreSplitSide) = switch direction {
        case "left": (.horizontal, .before)
        case "up": (.vertical, .before)
        case "down": (.vertical, .after)
        default: (.horizontal, .after)
        }
        do {
            try await api.moveBlock(session: info.sessionID, block: id, anchor: target, direction: axis, side: side)
        } catch {
            self.error = Self.message(error)
        }
        await readView(info.sessionID)
    }

    /// New Tab: a window with one shell in `session` (the selected one).
    func newTab(in session: String? = nil) async {
        guard let api, let session = session ?? selectedSession ?? sessions.first else {
            await newSession(); return
        }
        do {
            try await api.newWindow(session: session)
            await readView(session)
            selectedSession = session
            selectedBlock = selectedWindow?.focusedBlockID
            synchronizeTerminalStream()
        } catch {
            self.error = Self.message(error)
        }
    }

    /// New Session: `session.create` with one shell, then shows it.
    func newSession() async {
        guard let api else { return }
        do {
            let id = try await api.createSession()
            if let list = try? await api.sessions() { applySessionList(list) }
            await readView(id)
            select(session: id)
        } catch {
            self.error = Self.message(error)
        }
    }

    func closeTab(_ tab: KoreTabRef) async {
        guard let api else { return }
        let win = window(tab)
        let closedLabel: String = {
            if let win, !Self.isDefaultWindowLabel(win) { return win.label }
            if let bid = win?.focusedBlockID ?? win?.blockIDs.first, let b = block(bid) {
                if !b.title.isEmpty { return b.title }
                if !b.label.isEmpty { return b.label }
            }
            return win?.label ?? ShellL10n.tr("pane.default_tab")
        }()
        let snapshotView = views[tab.sessionID]
        let snapshotSelectedBlock = selectedBlock
        if var view = snapshotView,
           let wIdx = view.windows.firstIndex(where: { $0.windowID == tab.windowID }) {
            view.windows.remove(at: wIdx)
            if view.activeWindowID == tab.windowID {
                let nextWin = view.windows.indices.contains(wIdx) ? view.windows[wIdx] : view.windows.last
                view.activeWindowID = nextWin?.windowID
            }
            views[tab.sessionID] = view
            reconcileSelection()
        }
        undoCloseCount += 1
        showUndoBanner(label: closedLabel)

        do {
            if let stream = terminalStream,
               (try? await stream.callControl(method: "session.close_window",
                                              payload: ["session_id": .string(tab.sessionID),
                                                        "window_id": .string(tab.windowID),
                                                        "undoable": .bool(true)])) != nil {
                // Confirmed via WS control plane
            } else {
                try await api.closeWindow(session: tab.sessionID, window: tab.windowID, undoable: true)
            }
        } catch {
            if let snapshotView { views[tab.sessionID] = snapshotView }
            selectedBlock = snapshotSelectedBlock
            undoCloseCount = max(0, undoCloseCount - 1)
            dismissUndoBanner()
            self.error = Self.message(error)
        }
        await readView(tab.sessionID)
    }

    func closeSession(_ session: String) async {
        guard let api else { return }
        let closedLabel = sessionLabel(session)
        let snapshotList = sessionList
        let snapshotViews = views
        let snapshotSelectedSession = selectedSession
        let snapshotSelectedBlock = selectedBlock
        sessionList.removeAll { $0.sessionID == session }
        views.removeValue(forKey: session)
        reconcileSelection()
        undoCloseCount += 1
        showUndoBanner(label: closedLabel)

        do {
            if let stream = terminalStream,
               (try? await stream.callControl(method: "session.destroy",
                                              payload: ["session_id": .string(session),
                                                        "undoable": .bool(true)])) != nil {
                // Confirmed via WS control plane
            } else {
                try await api.destroySession(session, undoable: true)
            }
        } catch {
            sessionList = snapshotList
            views = snapshotViews
            selectedSession = snapshotSelectedSession
            selectedBlock = snapshotSelectedBlock
            undoCloseCount = max(0, undoCloseCount - 1)
            dismissUndoBanner()
            self.error = Self.message(error)
        }
        if let list = try? await api.sessions() { applySessionList(list) }
    }

    /// Move Tab Up/Down: `session.move_window` one step (optimistic <16ms).
    func moveTab(_ tab: KoreTabRef, by step: Int) {
        let ids = windows(in: tab.sessionID).map(\.windowID)
        guard let index = ids.firstIndex(of: tab.windowID) else { return }
        let target = index + step
        guard ids.indices.contains(target) else { return }
        // Before the window that will follow it; nil puts it last.
        let before: String? = step < 0 ? ids[target] : (target + 1 < ids.count ? ids[target + 1] : nil)
        if var view = views[tab.sessionID],
           let fromIdx = view.windows.firstIndex(where: { $0.windowID == tab.windowID }) {
            let item = view.windows.remove(at: fromIdx)
            view.windows.insert(item, at: min(max(0, target), view.windows.count))
            views[tab.sessionID] = view
        }
        mutate(tab.sessionID) { try await $0.moveWindow(session: tab.sessionID, window: tab.windowID, before: before) }
    }

    /// Reorders `tab` before `target` (same session) or transfers it into `target.sessionID`
    /// and places it before `target.windowID` (cross-session drag & drop, optimistic <16ms).
    func dropTab(_ source: KoreTabRef, onto target: KoreTabRef) {
        guard source != target else { return }
        if source.sessionID == target.sessionID {
            if var view = views[source.sessionID],
               let fromIdx = view.windows.firstIndex(where: { $0.windowID == source.windowID }),
               let toIdx = view.windows.firstIndex(where: { $0.windowID == target.windowID }) {
                let item = view.windows.remove(at: fromIdx)
                let adjusted = fromIdx < toIdx ? max(0, toIdx - 1) : toIdx
                view.windows.insert(item, at: min(adjusted, view.windows.count))
                views[source.sessionID] = view
            }
            mutate(source.sessionID) { try await $0.moveWindow(session: source.sessionID, window: source.windowID, before: target.windowID) }
        } else {
            mutate(source.sessionID) { [weak self] api in
                try await api.transferWindow(session: source.sessionID, window: source.windowID, to: target.sessionID)
                try? await api.moveWindow(session: target.sessionID, window: source.windowID, before: target.windowID)
                await self?.readView(target.sessionID)
                self?.select(tab: KoreTabRef(sessionID: target.sessionID, windowID: source.windowID))
            }
        }
    }

    /// Move to Session: `session.transfer_window`.
    func moveTab(_ tab: KoreTabRef, to session: String) {
        guard tab.sessionID != session else { return }
        mutate(tab.sessionID) { [weak self] api in
            try await api.transferWindow(session: tab.sessionID, window: tab.windowID, to: session)
            await self?.readView(session)
            self?.select(session: session)
        }
    }

    func moveTabToAdjacentSession(_ tab: KoreTabRef, step: Int) {
        let list = sessions
        guard list.count > 1, let idx = list.firstIndex(of: tab.sessionID) else { return }
        let target = list[(idx + step + list.count) % list.count]
        moveTab(tab, to: target)
    }

    func closeOtherTabs(except tab: KoreTabRef) async {
        let others = windows(in: tab.sessionID)
            .map(\.windowID)
            .filter { $0 != tab.windowID }
        for wid in others {
            await closeTab(KoreTabRef(sessionID: tab.sessionID, windowID: wid))
        }
    }

    func toggleMute(tab: KoreTabRef) {
        if mutedTabs.contains(tab) { mutedTabs.remove(tab) } else { mutedTabs.insert(tab) }
    }

    func toggleUnread(tab: KoreTabRef) {
        if unreadTabs.contains(tab) { unreadTabs.remove(tab) } else { unreadTabs.insert(tab) }
    }

    func sessionLink(for sessionID: String) -> String {
        if let url = URL(string: address), let host = url.host, !host.isEmpty {
            let portPart = url.port.map { ":\($0)" } ?? ""
            return "kore://session/\(sessionID)?host=\(host)\(portPart)"
        }
        return "kore://session/\(sessionID)"
    }

    /// Active OSC 9;4 progress state among blocks in `tab`, if any.
    func tabProgress(for tab: KoreTabRef) -> KoreTerminalProgressState? {
        guard let win = window(tab) else { return nil }
        for bid in win.blockIDs {
            let prog = livePanes.entry(for: bid).progress
            if let state = prog.state, state != .remove {
                return prog
            }
        }
        return nil
    }

    /// Most recent OSC 133 command-end exit code among blocks in `tab`, if any.
    func tabExitCode(for tab: KoreTabRef) -> Int32? {
        guard let win = window(tab) else { return nil }
        for bid in win.blockIDs {
            if let prompt = livePanes.entry(for: bid).lastSemanticPrompt,
               prompt.kind == .commandEnd, prompt.hasExitCode {
                return prompt.exitCode
            }
        }
        return nil
    }

    /// Whether any block in `tab` has unread OSC 9/777 notifications or manual unread flag.
    func tabHasUnread(_ tab: KoreTabRef) -> Bool {
        if mutedTabs.contains(tab) { return false }
        if unreadTabs.contains(tab) { return true }
        guard selectedTab != tab, let win = window(tab) else { return false }
        return win.blockIDs.contains { livePanes.entry(for: $0).hasNotifications }
    }

    /// Move Session Up/Down: `session.move` one step (optimistic <16ms).
    func moveSession(_ session: String, by step: Int) {
        let ids = sessions
        guard let index = ids.firstIndex(of: session), ids.indices.contains(index + step) else { return }
        let target = index + step
        let before: String? = step < 0 ? ids[target] : (target + 1 < ids.count ? ids[target + 1] : nil)
        let moved = sessionList.remove(at: index)
        sessionList.insert(moved, at: min(max(0, target), sessionList.count))
        mutate(nil, refreshList: true) { try await $0.moveSession(session, before: before) }
    }

    /// Rename Pane: `session.set_block_label`; empty restores the default (optimistic <16ms).
    func renameBlock(_ id: String, title: String) async {
        guard let info = block(id) else { return }
        if var view = views[info.sessionID],
           let wIdx = view.windows.firstIndex(where: { $0.windowID == info.windowID }) {
            for lIdx in view.windows[wIdx].layers.indices {
                if let bIdx = view.windows[wIdx].layers[lIdx].blocks.firstIndex(where: { $0.blockID == id }) {
                    view.windows[wIdx].layers[lIdx].blocks[bIdx].label = title
                }
            }
            views[info.sessionID] = view
        }
        mutate(info.sessionID) { try await $0.setLabel(session: info.sessionID, block: id, label: title) }
    }

    /// Rename Tab: `session.set_window_label`; empty restores the default (optimistic <16ms).
    func renameTab(_ tab: KoreTabRef, title: String) {
        if var view = views[tab.sessionID],
           let wIdx = view.windows.firstIndex(where: { $0.windowID == tab.windowID }) {
            view.windows[wIdx].label = title
            views[tab.sessionID] = view
        }
        mutate(tab.sessionID) { try await $0.setLabel(session: tab.sessionID, window: tab.windowID, label: title) }
    }

    /// Rename Session: `session.set_label`; empty restores the server's (optimistic <16ms).
    func renameSession(_ session: String, title: String) {
        if let idx = sessionList.firstIndex(where: { $0.sessionID == session }) {
            sessionList[idx].label = title
        }
        if var view = views[session] {
            view.label = title
            views[session] = view
        }
        mutate(session, refreshList: true) { try await $0.setLabel(session: session, label: title) }
    }

    func sendTerminalInput(blockID: String, bytes: Data, sequenced: Bool = true) {
        terminalStream?.sendInput(blockID: blockID, bytes: bytes, sequenced: sequenced)
    }

    /// Encodes a key with the pane's terminal modes and the Option-as-Alt
    /// setting (`KoreOptionAsAlt`), then sends it.
    func sendTerminalKey(blockID: String, _ event: KoreKeyEvent) {
        terminalStream?.sendKey(blockID: blockID, event, optionAsAlt: KoreOptionAsAlt.effective())
    }

    /// Committed keyboard or input-method text, sent as typed.
    func sendTerminalText(blockID: String, _ text: String) {
        terminalStream?.sendTextInput(blockID: blockID, text)
    }

    /// Clipboard text, bracketed when the program asked for it. A paste
    /// that could run commands before it can be reviewed (a line break
    /// without bracketed paste, control characters, the bracketed-paste end
    /// marker) waits in `unsafePaste` for confirmation, as in Rex and Ghostty.
    func sendTerminalPaste(blockID: String, _ text: String) {
        guard let stream = terminalStream else { return }
        if stream.pasteNeedsConfirmation(blockID: blockID, text) {
            unsafePaste = KoreUnsafePaste(blockID: blockID, text: text)
            return
        }
        stream.sendPaste(blockID: blockID, text)
    }

    /// The person confirmed the unsafe paste.
    func confirmUnsafePaste() {
        guard let paste = unsafePaste else { return }
        unsafePaste = nil
        terminalStream?.sendPaste(blockID: paste.blockID, paste.text)
    }

    func terminalCursorCell(blockID: String) -> KoreGridPoint? {
        terminalStream?.cursorCell(blockID: blockID)
    }

    /// The keyboard hooks of a pane's input view.
    func terminalKeyboard(blockID id: String, onPreedit: @escaping (String, Int?) -> Void = { _, _ in }) -> TerminalKeyboardConfig {
        TerminalKeyboardConfig(
            optionAsAlt: { KoreOptionAsAlt.effective() },
            onKey: { [weak self] in self?.sendTerminalKey(blockID: id, $0) },
            onText: { [weak self] in self?.sendTerminalText(blockID: id, $0) },
            onPaste: { [weak self] in self?.sendTerminalPaste(blockID: id, $0) },
            cursorCell: { [weak self] in self?.terminalCursorCell(blockID: id) },
            gridColumns: { [weak self] in self?.terminalStream?.gridColumns(blockID: id) },
            onPreedit: { [weak self] text, caret in
                // Composition happens at the live cursor: a scrolled-back
                // view returns to the bottom, as terminals do on typing.
                if !text.isEmpty { self?.scrollTerminalToBottom(blockID: id) }
                onPreedit(text, caret)
            }
        )
    }

    func reportTerminalSize(blockID: String, cols: Int, rows: Int, force: Bool = false) {
        terminalSizes[blockID] = (cols, rows)
        terminalStream?.reportViewportSize(blockID: blockID, cols: cols, rows: rows, force: force)
    }

    #if os(iOS)
    func registerVisibleSizeReporter(_ token: UUID, for blockID: String) {
        visibleSizeReporters[blockID, default: []].insert(token)
    }

    func unregisterVisibleSizeReporter(_ token: UUID, for blockID: String) {
        guard var tokens = visibleSizeReporters[blockID] else { return }
        tokens.remove(token)
        if tokens.isEmpty {
            visibleSizeReporters.removeValue(forKey: blockID)
            releaseTerminalSize(blockID: blockID)
        } else {
            visibleSizeReporters[blockID] = tokens
        }
    }

    func releaseTerminalSize(blockID: String) {
        terminalSizes.removeValue(forKey: blockID)
        terminalStream?.releaseViewportSize(blockID: blockID)
    }
    #endif

    func loadScrollback(blockID: String, count: Int = 200) {
        terminalStream?.loadScrollback(blockID: blockID, count: count)
    }

    func scrollTerminal(blockID: String, lines: Int) {
        terminalStream?.scroll(blockID: blockID, lines: lines)
    }

    func scrollTerminalToBottom(blockID: String) {
        terminalStream?.scrollToBottom(blockID: blockID)
    }

    func beginTerminalSelection(blockID: String, at point: KoreGridPoint, rectangular: Bool,
                                granularity: KoreTerminalPaneRenderState.SelectionGranularity = .cell) {
        terminalStream?.beginSelection(blockID: blockID, at: point, rectangular: rectangular, granularity: granularity)
    }

    func selectAllTerminal(blockID: String) {
        terminalStream?.selectAll(blockID: blockID)
    }

    @discardableResult
    func autoscrollTerminalSelection(blockID: String, toward point: KoreGridPoint) -> Bool {
        terminalStream?.autoscrollSelection(blockID: blockID, toward: point) ?? false
    }

    func terminalReportsMouse(blockID: String) -> Bool {
        terminalStream?.reportsMouse(blockID: blockID) ?? false
    }

    @discardableResult
    func sendTerminalMouse(blockID: String, _ action: KoreMouseAction, button: KoreMouseButton?, cell: KoreGridPoint,
                           modifiers: KoreMouseModifiers, buttonsHeld: Bool) -> Bool {
        terminalStream?.sendMouse(blockID: blockID, action, button: button, cell: cell,
                                  modifiers: modifiers, buttonsHeld: buttonsHeld) ?? false
    }

    func terminalWheel(blockID: String, lines: Int, cell: KoreGridPoint, modifiers: KoreMouseModifiers) {
        terminalStream?.wheel(blockID: blockID, lines: lines, cell: cell, modifiers: modifiers)
    }

    func extendTerminalSelection(blockID: String, to point: KoreGridPoint) {
        terminalStream?.extendSelection(blockID: blockID, to: point)
    }

    func clearTerminalSelection(blockID: String) {
        terminalStream?.clearSelection(blockID: blockID)
    }

    func terminalCanScroll(blockID: String) -> Bool {
        terminalStream?.acceptsWheel(blockID: blockID) ?? false
    }

    func terminalSelectedText(blockID: String) -> String? {
        terminalStream?.selectedText(blockID: blockID)
    }

    func sendTerminalFocus(blockID: String, focused: Bool) {
        terminalStream?.sendFocus(blockID: blockID, focused: focused)
    }

    func searchTerminal(blockID: String, query: String, caseSensitive: Bool = false) -> [KoreTerminalPaneRenderState.SearchMatch] {
        terminalStream?.searchMatches(blockID: blockID, query: query, caseSensitive: caseSensitive) ?? []
    }

    func scrollTerminalToDocumentRow(blockID: String, row: Int) {
        terminalStream?.scrollToDocumentRow(blockID: blockID, row: row)
    }

    func visibleTerminalFindHighlights(blockID: String, matches: [KoreTerminalPaneRenderState.SearchMatch],
                                       currentIndex: Int?) -> [KoreFindHighlight] {
        terminalStream?.visibleFindHighlights(blockID: blockID, matches: matches, currentIndex: currentIndex) ?? []
    }

    func terminalHyperlink(at point: KoreGridPoint, blockID: String) -> KoreHoveredLink? {
        terminalStream?.hyperlink(at: point, blockID: blockID)
    }

    func reconnectTerminal() {
        terminalStream?.restart()
    }

    /// Clears local UI caches (recent directories, unread/muted tab state) and reconnects cleanly.
    func clearLocalCachesAndReconnect() async {
        recentDirsByHost.removeAll()
        UserDefaults.standard.removeObject(forKey: Self.recentDirsDefaultsKey)
        mutedTabs.removeAll()
        unreadTabs.removeAll()
        focusBackStack.removeAll()
        focusForwardStack.removeAll()
        updateFocusNavigationFlags()
        if let activeHostID {
            await connect(toHost: activeHostID)
        } else if connected {
            reconnectTerminal()
            await refresh()
        }
    }

    func openURL(_ url: URL) {
        lastOpenURL = url
        #if canImport(UIKit)
        UIApplication.shared.open(url)
        #elseif canImport(AppKit)
        NSWorkspace.shared.open(url)
        #endif
    }

    func dismissNotification(_ notification: KoreTerminalNotification) {
        livePanes.dismissNotification(notification)
    }

    func terminalPane(for blockID: String) -> KoreTerminalPaneState? {
        livePanes.paneState(for: blockID)
    }

    /// The per-frame state (grid, selection) of a tracked engine pane. Not
    /// published here: only the pane's own view observes it.
    func terminalScreen(for blockID: String) -> KoreTerminalPaneScreen? {
        terminalStream?.screen(for: blockID)
    }

    private func startTerminalStream(endpoint: KoreEndpoint) {
        terminalStream?.stop()
        terminalObservers.removeAll()
        let config = URLSessionConfiguration.ephemeral
        config.waitsForConnectivity = false
        let session = URLSession(configuration: config, delegate: KoreConnectionSessionDelegate(pin: endpoint.tlsPin),
                                 delegateQueue: nil)
        let stream = KoreTerminalStreamController(endpoint: endpoint,
                                                  identity: KoreClientIdentity.process(kind: Self.clientKind),
                                                  clientKind: Self.clientKind, session: session,
                                                  frameScheduler: KoreDisplayFrameClock(),
                                                  readsLayoutTree: false)
        terminalStream = stream
        stream.onControlEvents = { [weak self, weak stream] events in
            guard let self, self.terminalStream === stream else { return }
            self.handle(events)
        }
        terminalObservers = [
            stream.$state.sink { [weak self, weak stream] state in
                guard let self, self.terminalStream === stream else { return }
                self.livePanes.updateStreamState(state)
            },
            stream.$panes.sink { [weak self, weak stream] panes in
                guard let self, self.terminalStream === stream else { return }
                self.livePanes.syncPanes(panes)
            },
            stream.$lastRTTms.sink { [weak self, weak stream] rtt in
                guard let self, self.terminalStream === stream else { return }
                self.telemetry.updateRTT(rtt)
            }
        ]
        synchronizeTerminalStream()
        stream.start()
    }

    /// Tracks every pane of the shown window, every layer, so split and
    /// floating panes stay live while focus moves between them (Rex: all
    /// visible panes are live); panes of other windows are dropped. The
    /// selected pane gets the daemon's priority tier.
    private func synchronizeTerminalStream() {
        guard connected, let terminalStream else { return }
        // Only track `.terminal` blocks on the VT/PTY stream; non-terminal panels (`file`, `browser`)
        // have zero PTYs and must never open terminal streams.
        let tracked = (selectedWindow?.blockIDs ?? []).filter { block($0)?.panelKind == .terminal }
        let known = Set(views.values.flatMap { $0.windows.flatMap(\.blockIDs) })
        terminalSizes = terminalSizes.filter { known.contains($0.key) }
        #if os(iOS)
        visibleSizeReporters = visibleSizeReporters.filter { known.contains($0.key) }
        #endif
        terminalStream.setTrackedBlocks(tracked)
        for id in tracked {
            if let size = terminalSizes[id] { terminalStream.reportViewportSize(blockID: id, cols: size.cols, rows: size.rows) }
        }
        let activeTerminalBlock = selectedBlock.flatMap { block($0)?.panelKind == .terminal ? $0 : nil }
        terminalStream.select(block: activeTerminalBlock)
    }

    /// Keeps the selection on something that exists: the selected session,
    /// else the first; its active window's focused pane, else the first.
    /// The server's focus wins once its view arrives.
    private func reconcileSelection(synchronizeStream: Bool = true) {
        if !sessions.contains(selectedSession ?? "") {
            // A session with a window to show, as Rex opens on one.
            selectedSession = sessions.first { views[$0]?.activeWindow != nil } ?? sessions.first
        }
        let window = selectedWindow
        let ids = window?.blockIDs ?? []
        if let focused = window?.focusedBlockID, ids.contains(focused) {
            if selectedBlock != focused { selectedBlock = focused }
        } else if !ids.contains(selectedBlock ?? "") {
            selectedBlock = ids.first
        }
        if synchronizeStream { synchronizeTerminalStream() }
    }

    static func message(_ error: Error) -> String {
        if let api = error as? KoreAPIError {
            switch api {
            case .invalidResponse: return "The server sent a response Kore can't read."
            case let .server(status, message):
                return status == 401 ? "The server refused the token (HTTP 401)." : "Server error \(status): \(message)"
            case let .rejected(message): return "The server refused the request: \(message)"
            }
        }
        return error.localizedDescription
    }

}

private extension String {
    var nonEmptyLabel: String? { isEmpty ? nil : self }
}
