import Combine
import CoreImage
import CoreImage.CIFilterBuiltins
import Foundation
import SwiftUI
import KoreDesign
import KoreProtocol
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

// MARK: - Canonical Tab Definition

enum HostCommandCenterTab: String, CaseIterable, Identifiable, Sendable {
    case hosts
    case pairing
    case tunnels
    case notifications

    var id: String { rawValue }

    @MainActor
    var title: String {
        switch self {
        case .hosts: return SettingsL10n.tr("hosts.tab.hosts")
        case .pairing: return SettingsL10n.tr("hosts.tab.pairing")
        case .tunnels: return SettingsL10n.tr("hosts.tab.tunnels")
        case .notifications: return SettingsL10n.tr("hosts.tab.notifications")
        }
    }

    @MainActor
    var shortTitle: String {
        switch self {
        case .hosts: return SettingsL10n.tr("hosts.tab.hosts_short")
        case .pairing: return SettingsL10n.tr("hosts.tab.pairing_short")
        case .tunnels: return SettingsL10n.tr("hosts.tab.tunnels_short")
        case .notifications: return SettingsL10n.tr("hosts.tab.notifications_short")
        }
    }

    var systemImage: String {
        switch self {
        case .hosts: return "server.rack"
        case .pairing: return "qrcode"
        case .tunnels: return "arrow.left.arrow.right"
        case .notifications: return "bell.badge"
        }
    }
}

// MARK: - Daemon API Wire Models

private struct CommandCenterPeerRow: Codable, Identifiable, Sendable {
    let nodeIP: String
    let hostname: String
    let label: String
    let baseURL: String
    let sessions: Int
    let lastSeen: UInt64

    var id: String { nodeIP }

    enum CodingKeys: String, CodingKey {
        case nodeIP = "node_ip"
        case hostname, label, sessions
        case baseURL = "base_url"
        case lastSeen = "last_seen"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        nodeIP = (try? c.decode(String.self, forKey: .nodeIP)) ?? ""
        hostname = (try? c.decode(String.self, forKey: .hostname)) ?? ""
        label = (try? c.decode(String.self, forKey: .label)) ?? ""
        baseURL = (try? c.decode(String.self, forKey: .baseURL)) ?? ""
        sessions = (try? c.decode(Int.self, forKey: .sessions)) ?? 0
        lastSeen = (try? c.decode(UInt64.self, forKey: .lastSeen)) ?? 0
    }
}

private struct CommandCenterPeersResponse: Decodable {
    let ok: Bool?
    let peers: [CommandCenterPeerRow]?
}

private struct CommandCenterJoinResponse: Decodable {
    let ok: Bool?
    let command: String?
}

private struct CommandCenterPairSession: Codable, Sendable {
    let ok: Bool?
    let sessionID: String
    let code: String
    let verifyCode: String
    let uri: String
    let qrText: String?
    let expiresAt: UInt64
    let ttlSeconds: UInt64
    let addrs: [String]
    let tlsFingerprint: String?

    enum CodingKeys: String, CodingKey {
        case ok, code, uri, addrs
        case sessionID = "session_id"
        case verifyCode = "verify_code"
        case qrText = "qr_text"
        case expiresAt = "expires_at"
        case ttlSeconds = "ttl_s"
        case tlsFingerprint = "tls_fingerprint"
    }
}

private struct CommandCenterPairedDevice: Codable, Identifiable, Sendable {
    let tokenID: String
    let deviceName: String
    let clientKind: String
    let scope: [String]
    let createdAt: UInt64
    let lastUsedAt: UInt64

    var id: String { tokenID }

    enum CodingKeys: String, CodingKey {
        case scope
        case tokenID = "token_id"
        case deviceName = "device_name"
        case clientKind = "client_kind"
        case createdAt = "created_at"
        case lastUsedAt = "last_used_at"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        tokenID = (try? c.decode(String.self, forKey: .tokenID)) ?? ""
        deviceName = (try? c.decode(String.self, forKey: .deviceName)) ?? ""
        clientKind = (try? c.decode(String.self, forKey: .clientKind)) ?? "client"
        scope = (try? c.decode([String].self, forKey: .scope)) ?? []
        createdAt = (try? c.decode(UInt64.self, forKey: .createdAt)) ?? 0
        lastUsedAt = (try? c.decode(UInt64.self, forKey: .lastUsedAt)) ?? 0
    }
}

private struct CommandCenterPairDevicesResponse: Decodable {
    let ok: Bool?
    let devices: [CommandCenterPairedDevice]?
}

private struct CommandCenterRemoteStatus: Decodable, Sendable {
    let ok: Bool?
    let running: Bool?
    let connected: Bool?
    let relayURL: String?
    let hostID: String?
    let effectiveURL: String?
    let lanURL: String?

    enum CodingKeys: String, CodingKey {
        case ok, running, connected
        case relayURL = "relay_url"
        case hostID = "host_id"
        case effectiveURL = "effective_url"
        case lanURL = "lan_url"
    }
}

private struct CommandCenterTunnel: Codable, Identifiable, Sendable {
    let id: String
    let listenPort: Int
    let targetHost: String
    let targetPort: Int
    let nodeIP: String
    let active: Bool
    let bytesTx: UInt64
    let bytesRx: UInt64
    let createdAt: UInt64

    enum CodingKeys: String, CodingKey {
        case id, active
        case listenPort = "listen_port"
        case targetHost = "target_host"
        case targetPort = "target_port"
        case nodeIP = "node_ip"
        case bytesTx = "bytes_tx"
        case bytesRx = "bytes_rx"
        case createdAt = "created_at"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = (try? c.decode(String.self, forKey: .id)) ?? UUID().uuidString
        listenPort = (try? c.decode(Int.self, forKey: .listenPort)) ?? 0
        targetHost = (try? c.decode(String.self, forKey: .targetHost)) ?? "127.0.0.1"
        targetPort = (try? c.decode(Int.self, forKey: .targetPort)) ?? 0
        nodeIP = (try? c.decode(String.self, forKey: .nodeIP)) ?? ""
        active = (try? c.decode(Bool.self, forKey: .active)) ?? false
        bytesTx = (try? c.decode(UInt64.self, forKey: .bytesTx)) ?? 0
        bytesRx = (try? c.decode(UInt64.self, forKey: .bytesRx)) ?? 0
        createdAt = (try? c.decode(UInt64.self, forKey: .createdAt)) ?? 0
    }
}

private struct CommandCenterTunnelsResponse: Decodable {
    let ok: Bool?
    let tunnels: [CommandCenterTunnel]?
    let error: String?
}

private struct CommandCenterNotifyChannel: Codable, Identifiable, Equatable, Sendable {
    var id: String
    var type: String
    var url: String
    var enabled: Bool
    var token: String?

    init(
        id: String = "ch_\(UUID().uuidString.prefix(8).lowercased())",
        type: String = "webhook",
        url: String,
        enabled: Bool = true,
        token: String? = nil
    ) {
        self.id = id
        self.type = type
        self.url = url
        self.enabled = enabled
        self.token = token
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = (try? c.decode(String.self, forKey: .id)) ?? "ch_\(UUID().uuidString.prefix(6).lowercased())"
        type = (try? c.decode(String.self, forKey: .type)) ?? "webhook"
        url = (try? c.decode(String.self, forKey: .url)) ?? ""
        enabled = (try? c.decode(Bool.self, forKey: .enabled)) ?? true
        token = try? c.decode(String.self, forKey: .token)
    }
}

private struct CommandCenterQuietHours: Codable, Equatable, Sendable {
    var enabled: Bool = false
    var start: String = "23:00"
    var end: String = "08:00"
}

private struct CommandCenterNotifyEvents: Codable, Equatable, Sendable {
    var waiting: Bool = true
    var error: Bool = true
    var done: Bool = true

    init(waiting: Bool = true, error: Bool = true, done: Bool = true) {
        self.waiting = waiting
        self.error = error
        self.done = done
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        waiting = (try? c.decode(Bool.self, forKey: .waiting)) ?? true
        error = (try? c.decode(Bool.self, forKey: .error)) ?? true
        done = (try? c.decode(Bool.self, forKey: .done)) ?? true
    }
}

private struct CommandCenterNotifyConfig: Codable, Equatable, Sendable {
    var enabled: Bool = false
    var cooldownSeconds: Int = 60
    var quietHours: CommandCenterQuietHours = CommandCenterQuietHours()
    var events: CommandCenterNotifyEvents = CommandCenterNotifyEvents()
    var channels: [CommandCenterNotifyChannel] = []

    enum CodingKeys: String, CodingKey {
        case enabled, events, channels
        case cooldownSeconds = "cooldown_s"
        case quietHours = "quiet_hours"
    }

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = (try? c.decode(Bool.self, forKey: .enabled)) ?? false
        cooldownSeconds = (try? c.decode(Int.self, forKey: .cooldownSeconds)) ?? 60
        quietHours = (try? c.decode(CommandCenterQuietHours.self, forKey: .quietHours)) ?? CommandCenterQuietHours()
        events = (try? c.decode(CommandCenterNotifyEvents.self, forKey: .events)) ?? CommandCenterNotifyEvents()
        channels = (try? c.decode([CommandCenterNotifyChannel].self, forKey: .channels)) ?? []
    }
}

private struct CommandCenterNotifyHistoryEntry: Codable, Identifiable, Sendable {
    let id: String
    let channelType: String
    let event: String
    let title: String
    let body: String
    let ok: Bool
    let statusCode: Int
    let error: String
    let ts: UInt64

    enum CodingKeys: String, CodingKey {
        case id, event, title, body, ok, error, ts
        case channelType = "channel_type"
        case statusCode = "status_code"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = (try? c.decode(String.self, forKey: .id)) ?? UUID().uuidString
        channelType = (try? c.decode(String.self, forKey: .channelType)) ?? "webhook"
        event = (try? c.decode(String.self, forKey: .event)) ?? ""
        title = (try? c.decode(String.self, forKey: .title)) ?? ""
        body = (try? c.decode(String.self, forKey: .body)) ?? ""
        ok = (try? c.decode(Bool.self, forKey: .ok)) ?? false
        statusCode = (try? c.decode(Int.self, forKey: .statusCode)) ?? 0
        error = (try? c.decode(String.self, forKey: .error)) ?? ""
        ts = (try? c.decode(UInt64.self, forKey: .ts)) ?? 0
    }
}

private struct CommandCenterConfigEnvelope: Decodable {
    struct Inner: Decodable {
        let notifications: CommandCenterNotifyConfig?
    }
    let ok: Bool?
    let config: Inner?
}

private struct CommandCenterNotifyHistoryEnvelope: Decodable {
    let ok: Bool?
    let enabled: Bool?
    let history: [CommandCenterNotifyHistoryEntry]?
    let config: CommandCenterNotifyConfig?
}

// MARK: - Daemon REST Helper

private enum CommandCenterDaemonAPI {
    static func request(
        endpoint: KoreEndpoint,
        path: String,
        method: String = "GET",
        jsonBody: Any? = nil
    ) async throws -> Data {
        let bodyData: Data?
        if let jsonBody {
            bodyData = try JSONSerialization.data(withJSONObject: jsonBody, options: [])
        } else {
            bodyData = nil
        }

        let session = endpoint.makeURLSession(configuration: .ephemeral)
        let shouldInvalidate = endpoint.tlsPin != nil
        defer {
            if shouldInvalidate {
                session.finishTasksAndInvalidate()
            }
        }
        let client = KoreHTTPClient(endpoint: endpoint, session: session)
        return try await client.send(path: path, method: method, body: bodyData)
    }

    static func probeLatencyMs(for profile: KoreHostProfile, token: String?) async -> Int? {
        for route in KoreHostRoute.prioritizedRoutes(for: profile) {
            let endpoint: KoreEndpoint?
            switch route {
            case .direct(let url, let pin):
                endpoint = try? KoreEndpoint(baseURL: url, token: token ?? "", tlsPin: pin)
            case .relay(let spec, let pin):
                if let url = spec.baseURL {
                    endpoint = try? KoreEndpoint(baseURL: url, token: token ?? "", tlsPin: pin, relayHostID: spec.hostID)
                } else {
                    endpoint = nil
                }
            default:
                endpoint = nil
            }
            guard let endpoint else { continue }

            let config = URLSessionConfiguration.ephemeral
            config.timeoutIntervalForRequest = 3.0
            config.timeoutIntervalForResource = 3.0
            let session = endpoint.makeURLSession(configuration: config)
            let shouldInvalidate = endpoint.tlsPin != nil
            defer {
                if shouldInvalidate {
                    session.finishTasksAndInvalidate()
                }
            }

            let start = Date()
            if let req = try? endpoint.request(path: "/api/v2/host", method: "GET"),
               let (_, resp) = try? await session.data(for: req),
               let http = resp as? HTTPURLResponse,
               (200..<500).contains(http.statusCode) {
                return max(1, Int((Date().timeIntervalSince(start) * 1000.0).rounded()))
            }
        }
        return nil
    }
}

// MARK: - CoreImage QR Renderer

private enum KoreQRCodeRenderer {
    private static let context = CIContext()

    static func generateCGImage(from string: String, scale: CGFloat = 10) -> CGImage? {
        guard !string.isEmpty else { return nil }
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(string.utf8)
        filter.correctionLevel = "M"
        guard let output = filter.outputImage else { return nil }
        let transformed = output.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
        return context.createCGImage(transformed, from: transformed.extent)
    }
}

// MARK: - Cross-Platform Formatting Utilities

@MainActor
private enum CommandCenterUtilities {
    static func copyToClipboard(_ text: String) {
        #if canImport(AppKit)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        #elseif canImport(UIKit)
        UIPasteboard.general.string = text
        #endif
    }

    static func formatBytes(_ bytes: UInt64) -> String {
        if bytes < 1024 { return "\(bytes) B" }
        let kb = Double(bytes) / 1024.0
        if kb < 1024 { return String(format: "%.1f KB", kb) }
        let mb = kb / 1024.0
        if mb < 1024 { return String(format: "%.1f MB", mb) }
        return String(format: "%.2f GB", mb / 1024.0)
    }

    static func formatRelativeUnix(_ epochSeconds: UInt64) -> String {
        guard epochSeconds > 0 else { return "—" }
        let now = UInt64(Date().timeIntervalSince1970)
        let delta = now > epochSeconds ? (now - epochSeconds) : 0
        if delta < 60 { return SettingsL10n.tr("hosts.list.just_now") }
        if delta < 3600 { return SettingsL10n.tr("hosts.list.minutes_ago", delta / 60) }
        if delta < 86_400 { return SettingsL10n.tr("hosts.list.hours_ago", delta / 3600) }
        return SettingsL10n.tr("hosts.list.days_ago", delta / 86_400)
    }

    static func formatRelativeDate(_ date: Date?) -> String {
        guard let date else { return SettingsL10n.tr("hosts.list.never_connected") }
        let sec = UInt64(max(0, date.timeIntervalSince1970))
        return formatRelativeUnix(sec)
    }

    static func transportLabel(for profile: KoreHostProfile) -> String {
        if let preferred = profile.preferredTransport {
            return preferred.rawValue.uppercased()
        }
        let raw = (profile.primaryEndpoint ?? "").lowercased()
        if raw.hasPrefix("https://") { return "HTTPS" }
        if raw.hasPrefix("http://") { return "HTTP" }
        if raw.hasPrefix("ssh://") { return "SSH" }
        if raw.hasPrefix("mosh://") { return "MOSH" }
        if raw.hasPrefix("relay://") { return "RELAY" }
        if raw.hasPrefix("unix://") { return "UNIX" }
        return "DIRECT"
    }

    static func transportTint(_ label: String) -> Color {
        switch label.uppercased() {
        case "HTTPS": return Color(koreHex: 0x22C55E)
        case "SSH": return Color(koreHex: 0xA855F7)
        case "MOSH": return Color(koreHex: 0xF59E0B)
        case "RELAY": return Color.orange
        case "UNIX": return Color(koreHex: 0x06B6D4)
        default: return Color(koreHex: 0x3B82F6)
        }
    }
}

// MARK: - Canonical Unified Hosts, Multi-Node, Pairing, Tunnels & Webhooks View

/// ONE canonical, unified Server & Multi-Node Host Management experience used BOTH:
/// 1. Directly inside Settings → `服务器与主机` (`embeddedInSettings: true`)
/// 2. Wrapped cleanly inside `HostCommandCenterSheet` (`embeddedInSettings: false`)
///
/// Converges local server status, live CPU/RAM/Disk/GPU node telemetry, remote hosts
/// (HTTPS/SSH/Mosh/Relay/Unix/Pairing), inline add/edit/delete, cluster federation peers,
/// SSH Agent config, QR pairing & paired devices, TCP port forwards (overflow-safe at 720pt
/// and 520pt), and daemon webhook rules into one coherent bilingual interface.
struct KoreUnifiedHostsView: View {
    @ObservedObject var model: WorkspaceModel
    @ObservedObject private var lang = SettingsLanguageStore.shared
    var settingsStore: KoreSettingsStore? = nil
    var embeddedInSettings: Bool = false
    var spotlightID: String? = nil

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    #if os(iOS)
    @ObservedObject private var iosHostStore = IOSHostStore.shared
    #endif

    @State private var selectedTab: HostCommandCenterTab
    @StateObject private var sysinfoPoller = KoreSysinfoPoller()

    // Toast feedback
    @State private var toastMessage: String?
    @State private var toastIsError: Bool = false

    // Tab 1 — Server Status, Saved Hosts & Cluster Peers
    @State private var serverStatus: KoreServerStatus?
    @State private var loadingStatus: Bool = false
    @State private var hostLatencies: [String: Int] = [:]
    @State private var probingLatencies: Bool = false
    @State private var showHostForm: Bool = false
    @State private var editingHostID: String? = nil
    @State private var formAddress: String = ""
    @State private var formName: String = ""
    @State private var formToken: String = ""
    @State private var formFingerprint: String = ""
    @State private var showFormToken: Bool = false
    @State private var savingHost: Bool = false
    @State private var hostPendingDelete: KoreHostProfile? = nil
    @State private var hoveredHostID: String? = nil
    @State private var clusterPeers: [CommandCenterPeerRow] = []
    @State private var joinCommand: String = ""
    @State private var copiedJoin: Bool = false

    // Tab 2 — Pairing & Devices & Relay
    @State private var pairTTL: Int = 300
    @State private var pairSession: CommandCenterPairSession? = nil
    @State private var pairQRImage: CGImage? = nil
    @State private var generatingPair: Bool = false
    @State private var copiedPairURI: Bool = false
    @State private var pairedDevices: [CommandCenterPairedDevice] = []
    @State private var loadingDevices: Bool = false
    @State private var revokingTokenID: String? = nil
    @State private var remoteStatus: CommandCenterRemoteStatus? = nil
    @State private var togglingRelay: Bool = false

    // Tab 3 — Port Forwards
    @State private var tunnels: [CommandCenterTunnel] = []
    @State private var loadingTunnels: Bool = false
    @State private var tunnelListenPort: String = ""
    @State private var tunnelTargetHost: String = "127.0.0.1"
    @State private var tunnelTargetPort: String = ""
    @State private var creatingTunnel: Bool = false
    @State private var closingTunnelID: String? = nil

    // Tab 4 — Server Webhooks
    @State private var notifyConfig = CommandCenterNotifyConfig()
    @State private var notifyHistory: [CommandCenterNotifyHistoryEntry] = []
    @State private var loadingNotify: Bool = false
    @State private var savingNotify: Bool = false
    @State private var testingNotify: Bool = false
    @State private var newChannelType: String = "webhook"
    @State private var newChannelURL: String = ""
    @State private var newChannelToken: String = ""

    init(
        model: WorkspaceModel,
        settingsStore: KoreSettingsStore? = nil,
        initialTab: HostCommandCenterTab = .hosts,
        embeddedInSettings: Bool = false,
        spotlightID: String? = nil
    ) {
        self.model = model
        self.settingsStore = settingsStore
        self._selectedTab = State(initialValue: initialTab)
        self.embeddedInSettings = embeddedInSettings
        self.spotlightID = spotlightID
    }

    private var isCompactLayout: Bool {
        #if os(iOS)
        return horizontalSizeClass == .compact
        #else
        return false
        #endif
    }

    private var savedHosts: [KoreHostProfile] {
        #if os(iOS)
        return KoreHostDirectory.ordered(iosHostStore.hosts, active: activeHostID)
        #else
        return KoreHostDirectory.ordered(model.hosts, active: activeHostID)
        #endif
    }

    private var activeHostID: String? {
        #if os(iOS)
        return iosHostStore.activeHostID ?? model.activeHostID
        #else
        return model.activeHostID
        #endif
    }

    private var activeHostDisplayName: String {
        if let active = savedHosts.first(where: { $0.id == activeHostID }) {
            return active.label
        }
        if let label = model.host?.label, !label.isEmpty { return label }
        if let hostname = model.host?.hostname, !hostname.isEmpty { return hostname }
        return model.connected
            ? SettingsL10n.tr("hosts.center.connected_fallback")
            : SettingsL10n.tr("hosts.center.disconnected")
    }

    private var activeTransportBadge: String {
        if let active = savedHosts.first(where: { $0.id == activeHostID }) {
            return CommandCenterUtilities.transportLabel(for: active)
        }
        if model.relayHostID != nil { return "RELAY" }
        #if os(macOS)
        if model.sshTunnel != nil { return "SSH" }
        if model.unixBridge != nil { return "UNIX" }
        if model.moshTransport != nil { return "MOSH" }
        #endif
        return model.address.lowercased().hasPrefix("https://") ? "HTTPS" : "DIRECT"
    }

    private var resolvedEndpoint: KoreEndpoint? {
        if let ep = model.activeEndpoint { return ep }
        guard model.connected,
              !model.address.isEmpty,
              let url = URL(string: model.address.contains("://") ? model.address : "http://\(model.address)") else {
            return nil
        }
        return try? KoreEndpoint(
            baseURL: url,
            token: model.token,
            tlsPin: model.tlsPin,
            relayHostID: model.relayHostID
        )
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            // Sliding 4-tab switcher
            ScrollView(.horizontal, showsIndicators: false) {
                SettingsSlidingSegmentedPicker(
                    options: HostCommandCenterTab.allCases.map { tab in
                        SettingsSegmentOption(
                            value: tab,
                            title: isCompactLayout ? tab.shortTitle : tab.title,
                            systemImage: tab.systemImage
                        )
                    },
                    selection: $selectedTab,
                    namespaceID: "unified-hosts-tab"
                )
            }

            if let toastMessage {
                toastBanner(message: toastMessage, isError: toastIsError)
                    .transition(.move(edge: .top).combined(with: .opacity))
            }

            Group {
                switch selectedTab {
                case .hosts:
                    hostsTabContent
                case .pairing:
                    pairingTabContent
                case .tunnels:
                    tunnelsTabContent
                case .notifications:
                    notificationsTabContent
                }
            }
            .id("unified-hosts-\(selectedTab.rawValue)-\(lang.resolvedLanguageCode)")
            .transition(.opacity)
        }
        .animation(reduceMotion ? nil : .snappy(duration: 0.22), value: selectedTab)
        .task(id: selectedTab) {
            if selectedTab == .hosts {
                refreshHostsList()
                syncSysinfoPoller()
            }
            await loadTabData(for: selectedTab)
        }
        .onChange(of: model.connected) { _, _ in
            syncSysinfoPoller()
            Task { await loadTabData(for: selectedTab) }
        }
        .onChange(of: spotlightID) { _, id in
            guard let id else { return }
            if id.contains("tunnels") {
                selectedTab = .tunnels
            } else if id.contains("paired") || id.contains("qr") {
                selectedTab = .pairing
            } else {
                selectedTab = .hosts
            }
        }
        .onDisappear {
            sysinfoPoller.stop()
        }
        .alert(
            SettingsL10n.tr("hosts.list.delete_title", hostPendingDelete?.label ?? ""),
            isPresented: Binding(
                get: { hostPendingDelete != nil },
                set: { if !$0 { hostPendingDelete = nil } }
            ),
            presenting: hostPendingDelete
        ) { profile in
            Button(SettingsL10n.tr("hosts.list.delete_cancel"), role: .cancel) {}
            Button(SettingsL10n.tr("hosts.list.delete_confirm"), role: .destructive) {
                deleteHost(profile)
            }
        } message: { _ in
            Text(SettingsL10n.tr("hosts.list.delete_msg"))
        }
    }

    private func syncSysinfoPoller() {
        if model.connected, let ep = resolvedEndpoint {
            sysinfoPoller.start(endpoint: ep, interval: 6.0)
        } else {
            sysinfoPoller.stop()
        }
    }

    // MARK: - Toast Banner

    private func toastBanner(message: String, isError: Bool) -> some View {
        HStack(spacing: 8) {
            Image(systemName: isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                .font(.system(size: 13))
                .foregroundStyle(isError ? Color(koreHex: 0xEF4444) : Color(koreHex: 0x22C55E))
            Text(message)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(theme.primaryText)
                .lineLimit(2)
            Spacer(minLength: 4)
            Button {
                withAnimation { toastMessage = nil }
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .bold))
                    .foregroundStyle(theme.secondaryText)
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(
            (isError ? Color.red : Color.green).opacity(colorScheme == .dark ? 0.18 : 0.11),
            in: RoundedRectangle(cornerRadius: 11, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .strokeBorder((isError ? Color.red : Color.green).opacity(0.32), lineWidth: 0.75)
        )
    }

    // MARK: - Tab 1: Hosts, Live Node Telemetry & Cluster Peers

    private var hostsTabContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            // 1. Active Server & Live Node Telemetry
            activeServerStatusCard
                .settingsStaggeredCard(index: 0)

            // 2. Saved Remote Hosts Section
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    Text(SettingsL10n.tr("hosts.list.header", savedHosts.count))
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(.primary)
                        .contentTransition(reduceMotion ? .identity : .numericText(value: Double(savedHosts.count)))
                        .animation(reduceMotion ? nil : .snappy(duration: 0.2), value: savedHosts.count)

                    Spacer()

                    Button {
                        Task { await probeAllLatencies() }
                    } label: {
                        HStack(spacing: 4) {
                            if probingLatencies {
                                ProgressView().controlSize(.mini)
                            } else {
                                Image(systemName: "waveform.path.ecg")
                                    .font(.system(size: 11))
                            }
                            Text(probingLatencies ? SettingsL10n.tr("hosts.list.probing") : SettingsL10n.tr("hosts.list.probe"))
                                .font(.system(size: 11.5, weight: .medium))
                        }
                        .padding(.horizontal, 9)
                        .frame(height: 27)
                    }
                    .koreGlassButton()
                    .disabled(savedHosts.isEmpty || probingLatencies)

                    Button {
                        withAnimation(reduceMotion ? nil : .snappy(duration: 0.24)) {
                            if showHostForm && editingHostID == nil {
                                showHostForm = false
                            } else {
                                beginAddHost()
                            }
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: showHostForm && editingHostID == nil ? "chevron.up" : "plus")
                                .font(.system(size: 11, weight: .semibold))
                            Text(showHostForm && editingHostID == nil ? SettingsL10n.tr("hosts.list.collapse") : SettingsL10n.tr("hosts.list.add"))
                                .font(.system(size: 11.5, weight: .semibold))
                        }
                        .padding(.horizontal, 10)
                        .frame(height: 27)
                    }
                    .koreGlassButton(prominent: true)
                }

                if showHostForm {
                    inlineHostEditorCard
                        .transition(.opacity.combined(with: .move(edge: .top)))
                }

                if savedHosts.isEmpty {
                    emptyCard(
                        icon: "server.rack",
                        title: SettingsL10n.tr("hosts.list.empty_title"),
                        subtitle: SettingsL10n.tr("hosts.list.empty_desc")
                    )
                } else {
                    VStack(spacing: 8) {
                        ForEach(savedHosts) { profile in
                            hostRowCard(profile)
                        }
                    }
                }
            }
            .settingsStaggeredCard(index: 1)

            // 3. Cluster Federation Peers
            if model.connected {
                clusterPeersCard
                    .settingsStaggeredCard(index: 2)
            }

            // 4. SSH Agent Settings (macOS Settings)
            #if os(macOS)
            if let settingsStore {
                sshAgentCard(store: settingsStore)
                    .settingsStaggeredCard(index: 3)
            }
            #endif
        }
    }

    private var activeServerStatusCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label(SettingsL10n.tr("hosts.status.title"), systemImage: "cpu")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                Button {
                    Task {
                        await loadServerStatus()
                        await sysinfoPoller.refreshNow(endpoint: resolvedEndpoint)
                    }
                } label: {
                    HStack(spacing: 4) {
                        if loadingStatus || sysinfoPoller.isLoading {
                            ProgressView().controlSize(.mini)
                        } else {
                            Image(systemName: "arrow.clockwise")
                                .font(.system(size: 11))
                        }
                        Text(SettingsL10n.tr("hosts.status.refresh"))
                            .font(.system(size: 11.5))
                    }
                }
                .buttonStyle(.borderless)
                .disabled(!model.connected || loadingStatus)
            }

            if model.connected {
                LiveHostTelemetryCard(
                    hostLabel: activeHostDisplayName,
                    hostname: model.host?.hostname,
                    transportBadge: activeTransportBadge,
                    online: model.connected,
                    isSelected: true,
                    sessionCount: model.sessions.count,
                    paneCount: model.allPaneIDs.count,
                    metrics: sysinfoPoller.primaryMetrics,
                    latencyMs: model.terminalRTTms ?? sysinfoPoller.latencyMs,
                    isLoading: sysinfoPoller.isLoading,
                    layoutMode: .compact,
                    onRefresh: {
                        Task { await sysinfoPoller.refreshNow(endpoint: resolvedEndpoint) }
                    }
                )

                if let st = serverStatus ?? model.serverStatus {
                    SettingsGroupedCard(padding: 12) {
                        statusRow(
                            SettingsL10n.tr("hosts.status.version_pid"),
                            value: "\(st.version ?? model.host?.version ?? "2.1.0") · PID \(st.pid)"
                        )
                        SettingsCardDivider(verticalPadding: 6)
                        statusRow(
                            SettingsL10n.tr("hosts.status.uptime"),
                            value: uptimeDescription(startedAt: st.startedAt, uptimeS: model.host?.uptimeS)
                        )
                        SettingsCardDivider(verticalPadding: 6)
                        HStack {
                            Text(SettingsL10n.tr("hosts.status.sessions"))
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                            Spacer()
                            SettingsNumericText(
                                text: "\(st.sessionCount)",
                                value: Double(st.sessionCount),
                                font: .system(size: 12, weight: .medium, design: .monospaced)
                            )
                        }
                        SettingsCardDivider(verticalPadding: 6)
                        statusRow(
                            SettingsL10n.tr("hosts.status.pairing_window"),
                            value: st.pairingState == "on"
                                ? SettingsL10n.tr("hosts.status.pairing_on")
                                : SettingsL10n.tr("hosts.status.pairing_off"),
                            tint: st.pairingState == "on" ? .green : .secondary
                        )
                        SettingsCardDivider(verticalPadding: 6)
                        statusRow(
                            SettingsL10n.tr("hosts.status.tailscale"),
                            value: st.tailscaleState == "running"
                                ? SettingsL10n.tr("hosts.status.tailscale_running")
                                : (st.tailscaleState ?? SettingsL10n.tr("hosts.status.not_configured")),
                            tint: st.tailscaleState == "running" ? .green : .secondary
                        )
                        if let fp = model.activeHost?.tlsFingerprint ?? model.tlsPin?.canonical, !fp.isEmpty {
                            SettingsCardDivider(verticalPadding: 6)
                            statusRow(SettingsL10n.tr("hosts.status.tls_fingerprint"), value: fp, mono: true)
                        }
                        if !st.listeners.isEmpty {
                            SettingsCardDivider(verticalPadding: 6)
                            VStack(alignment: .leading, spacing: 5) {
                                Text(SettingsL10n.tr("hosts.status.listeners"))
                                    .font(.system(size: 11.5, weight: .semibold))
                                    .foregroundStyle(.secondary)
                                ForEach(st.listeners) { listener in
                                    HStack(spacing: 6) {
                                        Text(listener.transport.uppercased())
                                            .font(.system(size: 9.5, weight: .bold, design: .monospaced))
                                            .padding(.horizontal, 6)
                                            .padding(.vertical, 2)
                                            .background(Color.accentColor.opacity(0.14), in: Capsule())
                                            .foregroundStyle(Color.accentColor)
                                        Text(listener.addresses.first ?? listener.endpoint)
                                            .font(.system(size: 11, design: .monospaced))
                                            .lineLimit(1)
                                            .truncationMode(.middle)
                                            .textSelection(.enabled)
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                SettingsGroupedCard(padding: 12) {
                    HStack(spacing: 10) {
                        Image(systemName: "wifi.slash")
                            .font(.system(size: 15))
                            .foregroundStyle(.secondary)
                        Text(SettingsL10n.tr("hosts.status.disconnected_hint"))
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
        }
        .id("remote.server.status")
    }

    private func statusRow(_ label: String, value: String, tint: Color? = nil, mono: Bool = true) -> some View {
        HStack(spacing: 8) {
            Text(label)
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
            Spacer(minLength: 8)
            Text(value)
                .font(mono ? .system(size: 11.5, design: .monospaced) : .system(size: 12, weight: .medium))
                .foregroundStyle(tint ?? .primary)
                .lineLimit(1)
                .truncationMode(.middle)
                .textSelection(.enabled)
        }
    }

    // MARK: - Inline Host Add / Edit Card

    private var inlineHostEditorCard: some View {
        let isPairURI = formAddress.trimmingCharacters(in: .whitespaces).lowercased().hasPrefix("kore://")
        return SettingsGroupedCard(padding: 14) {
            VStack(alignment: .leading, spacing: 11) {
                HStack {
                    Label(
                        editingHostID == nil ? SettingsL10n.tr("hosts.form.add_title") : SettingsL10n.tr("hosts.form.edit_title"),
                        systemImage: editingHostID == nil ? "plus.circle.fill" : "pencil.circle.fill"
                    )
                    .font(.system(size: 13, weight: .semibold))
                    Spacer()
                    Button {
                        withAnimation { showHostForm = false }
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                }

                styledTextField(
                    title: SettingsL10n.tr("hosts.form.address"),
                    placeholder: SettingsL10n.tr("hosts.form.address_placeholder"),
                    text: $formAddress,
                    monospaced: true
                )

                styledTextField(
                    title: SettingsL10n.tr("hosts.form.name"),
                    placeholder: SettingsL10n.tr("hosts.form.name_placeholder"),
                    text: $formName
                )

                if !isPairURI {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(SettingsL10n.tr("hosts.form.token"))
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.secondary)
                        HStack(spacing: 6) {
                            Group {
                                if showFormToken {
                                    TextField(SettingsL10n.tr("hosts.form.token_placeholder"), text: $formToken)
                                } else {
                                    SecureField(SettingsL10n.tr("hosts.form.token_placeholder"), text: $formToken)
                                }
                            }
                            .textFieldStyle(.plain)
                            .font(.system(size: 12, design: .monospaced))

                            Button {
                                showFormToken.toggle()
                            } label: {
                                Image(systemName: showFormToken ? "eye.slash" : "eye")
                                    .font(.system(size: 12))
                                    .foregroundStyle(.secondary)
                            }
                            .buttonStyle(.plain)
                            .help(showFormToken ? SettingsL10n.tr("hosts.form.token_hide") : SettingsL10n.tr("hosts.form.token_show"))
                        }
                        .padding(.horizontal, 10)
                        .frame(height: 32)
                        .background(fieldBackground, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .overlay(fieldBorder(radius: 8))
                    }

                    styledTextField(
                        title: SettingsL10n.tr("hosts.form.fingerprint"),
                        placeholder: SettingsL10n.tr("hosts.form.fingerprint_placeholder"),
                        text: $formFingerprint,
                        monospaced: true
                    )
                }

                HStack(spacing: 8) {
                    Spacer()
                    Button(SettingsL10n.tr("hosts.form.cancel")) {
                        withAnimation { showHostForm = false }
                    }
                    .controlSize(.small)

                    Button {
                        Task { await saveHostForm() }
                    } label: {
                        HStack(spacing: 5) {
                            if savingHost {
                                ProgressView().controlSize(.mini)
                                Text(SettingsL10n.tr("hosts.form.saving"))
                            } else {
                                Text(isPairURI
                                     ? SettingsL10n.tr("hosts.form.pair_connect")
                                     : (editingHostID == nil ? SettingsL10n.tr("hosts.form.save_connect") : SettingsL10n.tr("hosts.form.save")))
                            }
                        }
                        .font(.system(size: 12, weight: .semibold))
                        .padding(.horizontal, 12)
                        .frame(height: 28)
                    }
                    .koreGlassButton(prominent: true)
                    .disabled(savingHost || formAddress.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
    }

    // MARK: - Host Row Card

    private func hostRowCard(_ profile: KoreHostProfile) -> some View {
        let isActive = model.connected && activeHostID == profile.id
        let isConnecting = model.connectingHostID == profile.id
        let isDefault = profile.isDefault
        let err = model.hostErrors[profile.id]
        let transport = CommandCenterUtilities.transportLabel(for: profile)
        let transportTint = CommandCenterUtilities.transportTint(transport)
        let rtt = isActive ? (model.terminalRTTms ?? hostLatencies[profile.id]) : hostLatencies[profile.id]
        let isHovered = hoveredHostID == profile.id

        let statusDotColor: Color = {
            if isActive { return Color(koreHex: 0x22C55E) }
            if isConnecting { return .orange }
            if err != nil { return .red }
            return Color.secondary.opacity(0.45)
        }()
        let rowFill: Color = {
            if colorScheme == .dark {
                return Color.white.opacity(isHovered ? 0.085 : 0.055)
            }
            return Color.black.opacity(isHovered ? 0.048 : 0.028)
        }()
        let rowBorder: Color = {
            if isActive { return Color.accentColor.opacity(0.45) }
            return colorScheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.065)
        }()

        return VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .center, spacing: 10) {
                Circle()
                    .fill(statusDotColor)
                    .frame(width: 8, height: 8)

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(profile.label)
                            .font(.system(size: 13, weight: .semibold))
                            .lineLimit(1)

                        Text(transport)
                            .font(.system(size: 9.5, weight: .bold, design: .monospaced))
                            .foregroundStyle(transportTint)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1.5)
                            .background(transportTint.opacity(0.14), in: Capsule())

                        if isActive {
                            pillBadge(SettingsL10n.tr("hosts.list.badge_active"), color: Color(koreHex: 0x22C55E))
                        } else if isConnecting {
                            pillBadge(SettingsL10n.tr("hosts.list.badge_connecting"), color: .orange)
                        }

                        if isDefault {
                            HStack(spacing: 2) {
                                Image(systemName: "star.fill").font(.system(size: 8))
                                Text(SettingsL10n.tr("hosts.list.badge_default"))
                            }
                            .font(.system(size: 9.5, weight: .semibold))
                            .foregroundStyle(Color.accentColor)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1.5)
                            .background(Color.accentColor.opacity(0.14), in: Capsule())
                        }
                    }

                    HStack(spacing: 8) {
                        Text(profile.primaryEndpoint ?? "")
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)

                        if let rtt {
                            let rttColor: Color = rtt < 80 ? Color(koreHex: 0x22C55E) : (rtt < 200 ? .orange : .red)
                            SettingsNumericText(
                                text: "\(rtt) ms",
                                value: Double(rtt),
                                font: .system(size: 10.5, weight: .semibold, design: .monospaced),
                                color: rttColor
                            )
                        }
                    }
                }

                Spacer(minLength: 6)

                hostRowActions(profile: profile, isActive: isActive, isConnecting: isConnecting, isDefault: isDefault)
            }

            if let err {
                Label(err, systemImage: "exclamationmark.triangle.fill")
                    .font(.system(size: 11))
                    .foregroundStyle(.red)
                    .lineLimit(2)
            }
        }
        .padding(12)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(rowFill))
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(rowBorder, lineWidth: isActive ? 1.0 : 0.5)
        )
        .onHover { hovering in
            hoveredHostID = hovering ? profile.id : (hoveredHostID == profile.id ? nil : hoveredHostID)
        }
    }

    private func hostRowActions(
        profile: KoreHostProfile,
        isActive: Bool,
        isConnecting: Bool,
        isDefault: Bool
    ) -> some View {
        HStack(spacing: 5) {
            if isActive {
                Button(SettingsL10n.tr("hosts.list.disconnect")) {
                    disconnectHost(profile)
                }
                .controlSize(.small)
            } else {
                Button(SettingsL10n.tr("hosts.list.connect")) {
                    Task { await connectHost(profile) }
                }
                .koreGlassButton(prominent: true)
                .controlSize(.small)
                .disabled(isConnecting)
            }

            if !isDefault {
                iconActionButton(symbol: "star", helpText: SettingsL10n.tr("hosts.list.set_default")) {
                    setDefaultHost(profile)
                }
            }

            iconActionButton(symbol: "pencil", helpText: SettingsL10n.tr("hosts.list.edit")) {
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.22)) {
                    beginEditHost(profile)
                }
            }

            iconActionButton(symbol: "trash", tint: Color(koreHex: 0xEF4444), helpText: SettingsL10n.tr("hosts.list.delete")) {
                hostPendingDelete = profile
            }
        }
    }

    // MARK: - Cluster Peers Card

    private var clusterPeersCard: some View {
        SettingsGroupedCard(padding: 13) {
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Label(SettingsL10n.tr("hosts.cluster.title", clusterPeers.count), systemImage: "point.3.connected.trianglepath.dotted")
                        .font(.system(size: 12.5, weight: .semibold))
                    Spacer()
                    Button {
                        Task { await loadClusterPeers() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 11))
                    }
                    .buttonStyle(.borderless)
                }

                if clusterPeers.isEmpty {
                    Text(SettingsL10n.tr("hosts.cluster.empty"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(clusterPeers) { peer in
                        HStack(spacing: 8) {
                            Circle().fill(Color.green).frame(width: 6, height: 6)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(peer.label.isEmpty ? peer.hostname : peer.label)
                                    .font(.system(size: 12, weight: .medium))
                                Text("\(peer.nodeIP) · \(peer.baseURL)")
                                    .font(.system(size: 10.5, design: .monospaced))
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }
                            Spacer()
                            Text(SettingsL10n.tr("hosts.cluster.sessions", peer.sessions))
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(.secondary)
                        }
                    }
                }

                if !joinCommand.isEmpty {
                    SettingsCardDivider(verticalPadding: 4)
                    HStack(spacing: 8) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(SettingsL10n.tr("hosts.cluster.join_label"))
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(.secondary)
                            Text(joinCommand)
                                .font(.system(size: 11, design: .monospaced))
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .textSelection(.enabled)
                        }
                        Spacer()
                        Button {
                            CommandCenterUtilities.copyToClipboard(joinCommand)
                            copiedJoin = true
                            DispatchQueue.main.asyncAfter(deadline: .now() + 2) { copiedJoin = false }
                        } label: {
                            Label(
                                copiedJoin ? SettingsL10n.tr("hosts.cluster.copied") : SettingsL10n.tr("hosts.cluster.copy_join"),
                                systemImage: copiedJoin ? "checkmark" : "doc.on.doc"
                            )
                            .font(.system(size: 11))
                        }
                        .controlSize(.small)
                    }
                }
            }
        }
    }

    // MARK: - SSH Agent Card (macOS Settings)

    #if os(macOS)
    private func sshAgentCard(store: KoreSettingsStore) -> some View {
        let agentBinding = Binding<String>(
            get: { store.choice(forKey: "remote_hosts.ssh.agent") },
            set: { store.setChoice($0, forKey: "remote_hosts.ssh.agent") }
        )
        let customPathBinding = Binding<String>(
            get: { store.string(forKey: "remote_hosts.ssh.custom_path") },
            set: { store.setString($0, forKey: "remote_hosts.ssh.custom_path") }
        )

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("hosts.ssh.section"))
            SettingsGroupedCard {
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(SettingsL10n.tr("hosts.ssh.agent"))
                            .font(.system(size: 13))
                        Text(SettingsL10n.tr("schema.key.remote_hosts.ssh.agent.desc"))
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Picker("", selection: agentBinding) {
                        ForEach(["system", "secretive", "1password", "bitwarden", "yubikey_agent", "gpg_agent", "custom"], id: \.self) { opt in
                            Text(SettingsL10n.choiceLabel(forKey: "remote_hosts.ssh.agent", choice: opt)).tag(opt)
                        }
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                    .frame(maxWidth: 180, alignment: .trailing)
                }
                .id("remote_hosts.ssh.agent")

                if store.choice(forKey: "remote_hosts.ssh.agent") == "custom" {
                    SettingsCardDivider()
                    HStack(spacing: 12) {
                        Text(SettingsL10n.tr("hosts.ssh.custom_path"))
                            .font(.system(size: 13))
                        Spacer()
                        TextField(SettingsL10n.tr("hosts.ssh.custom_placeholder"), text: customPathBinding)
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 210)
                    }
                    .id("remote_hosts.ssh.custom_path")
                }
            }
        }
    }
    #endif

    // MARK: - Tab 2: Pairing QR, Relay & Paired Devices

    private var pairingTabContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            if !model.connected {
                notConnectedCard(feature: SettingsL10n.tr("hosts.tab.pairing"))
            } else {
                // 1. Pairing QR Card
                SettingsGroupedCard(padding: 14) {
                    VStack(alignment: .leading, spacing: 12) {
                        HStack(alignment: .center, spacing: 10) {
                            Image(systemName: "qrcode")
                                .font(.system(size: 18))
                                .foregroundStyle(Color.accentColor)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(SettingsL10n.tr("hosts.pairing.qr_title"))
                                    .font(.system(size: 13, weight: .semibold))
                                Text(SettingsL10n.tr("hosts.pairing.qr_desc"))
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(.secondary)
                            }
                            Spacer(minLength: 6)
                        }

                        HStack(spacing: 10) {
                            SettingsSlidingSegmentedPicker(
                                options: [
                                    SettingsSegmentOption(value: 300, title: SettingsL10n.tr("hosts.pairing.ttl_5m")),
                                    SettingsSegmentOption(value: 900, title: SettingsL10n.tr("hosts.pairing.ttl_15m")),
                                    SettingsSegmentOption(value: 1800, title: SettingsL10n.tr("hosts.pairing.ttl_30m")),
                                ],
                                selection: $pairTTL,
                                namespaceID: "pair-ttl-seg",
                                compact: true
                            )
                            Spacer()
                            Button {
                                Task { await generatePairingSession() }
                            } label: {
                                HStack(spacing: 5) {
                                    if generatingPair {
                                        ProgressView().controlSize(.mini)
                                        Text(SettingsL10n.tr("hosts.pairing.generating"))
                                    } else {
                                        Image(systemName: "qrcode.viewfinder")
                                        Text(pairSession == nil ? SettingsL10n.tr("hosts.pairing.generate") : SettingsL10n.tr("hosts.pairing.regenerate"))
                                    }
                                }
                                .font(.system(size: 12, weight: .semibold))
                                .padding(.horizontal, 10)
                                .frame(height: 28)
                            }
                            .koreGlassButton(prominent: pairSession == nil)
                            .disabled(generatingPair)
                        }

                        if let session = pairSession {
                            SettingsCardDivider(verticalPadding: 4)
                            HStack(alignment: .top, spacing: 14) {
                                if let cg = pairQRImage {
                                    Image(decorative: cg, scale: 1.0)
                                        .interpolation(.none)
                                        .resizable()
                                        .scaledToFit()
                                        .frame(width: 128, height: 128)
                                        .padding(8)
                                        .background(Color.white, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                }

                                VStack(alignment: .leading, spacing: 8) {
                                    HStack(spacing: 8) {
                                        Text(SettingsL10n.tr("hosts.pairing.verify_code"))
                                            .font(.system(size: 11.5))
                                            .foregroundStyle(.secondary)
                                        Text(formattedVerifyCode(session.verifyCode))
                                            .font(.system(size: 16, weight: .bold, design: .monospaced))
                                            .foregroundStyle(Color.accentColor)
                                            .padding(.horizontal, 8)
                                            .padding(.vertical, 2)
                                            .background(Color.accentColor.opacity(0.14), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                    }

                                    TimelineView(.periodic(from: .now, by: 1)) { ctx in
                                        let rem = max(0, Int(session.expiresAt) - Int(ctx.date.timeIntervalSince1970))
                                        Label(
                                            rem > 0
                                                ? SettingsL10n.tr("hosts.pairing.expires_in", formattedCountdown(rem))
                                                : SettingsL10n.tr("hosts.pairing.expired"),
                                            systemImage: rem > 0 ? "timer" : "clock.badge.exclamationmark"
                                        )
                                        .font(.system(size: 11.5, design: .monospaced))
                                        .foregroundStyle(rem > 30 ? Color.secondary : Color.orange)
                                    }

                                    Text(session.uri)
                                        .font(.system(size: 10.5, design: .monospaced))
                                        .foregroundStyle(.secondary)
                                        .lineLimit(2)
                                        .textSelection(.enabled)

                                    HStack(spacing: 8) {
                                        Button {
                                            CommandCenterUtilities.copyToClipboard(session.uri)
                                            copiedPairURI = true
                                            DispatchQueue.main.asyncAfter(deadline: .now() + 2) { copiedPairURI = false }
                                        } label: {
                                            Label(
                                                copiedPairURI ? SettingsL10n.tr("hosts.pairing.copied_uri") : SettingsL10n.tr("hosts.pairing.copy_uri"),
                                                systemImage: copiedPairURI ? "checkmark" : "doc.on.doc"
                                            )
                                        }
                                        .controlSize(.small)

                                        Button(SettingsL10n.tr("hosts.pairing.dismiss")) {
                                            withAnimation {
                                                pairSession = nil
                                                pairQRImage = nil
                                            }
                                        }
                                        .controlSize(.small)
                                    }
                                }
                                Spacer(minLength: 0)
                            }
                        }
                    }
                }
                .id("remote.paired.qr")

                // 2. Remote Relay Status Card
                SettingsGroupedCard(padding: 14) {
                    HStack(spacing: 10) {
                        Image(systemName: "network")
                            .font(.system(size: 16))
                            .foregroundStyle(.orange)
                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: 6) {
                                Text(SettingsL10n.tr("hosts.pairing.relay_title"))
                                    .font(.system(size: 13, weight: .semibold))
                                let running = remoteStatus?.running == true
                                let connected = remoteStatus?.connected == true
                                pillBadge(
                                    connected
                                        ? SettingsL10n.tr("hosts.pairing.relay_connected")
                                        : (running ? SettingsL10n.tr("hosts.pairing.relay_running") : SettingsL10n.tr("hosts.pairing.relay_stopped")),
                                    color: connected ? .green : (running ? .orange : .secondary)
                                )
                            }
                            Text(remoteStatus?.effectiveURL ?? remoteStatus?.relayURL ?? SettingsL10n.tr("hosts.pairing.relay_empty"))
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                                .lineLimit(2)
                        }
                        Spacer(minLength: 8)
                        let running = remoteStatus?.running == true
                        Button {
                            Task { await toggleRelay(start: !running) }
                        } label: {
                            if togglingRelay {
                                ProgressView().controlSize(.mini)
                            } else {
                                Text(running ? SettingsL10n.tr("hosts.pairing.relay_stop") : SettingsL10n.tr("hosts.pairing.relay_start"))
                                    .font(.system(size: 12, weight: .medium))
                            }
                        }
                        .koreGlassButton(prominent: !running)
                        .controlSize(.small)
                        .disabled(togglingRelay)
                    }
                }

                // 3. Paired Devices Card
                SettingsGroupedCard(padding: 14) {
                    VStack(alignment: .leading, spacing: 10) {
                        HStack {
                            Text(SettingsL10n.tr("hosts.pairing.devices_title", pairedDevices.count))
                                .font(.system(size: 13, weight: .semibold))
                            Spacer()
                            Button {
                                Task { await loadPairedDevices() }
                            } label: {
                                Image(systemName: "arrow.clockwise")
                                    .font(.system(size: 11.5))
                            }
                            .buttonStyle(.borderless)
                            .disabled(loadingDevices)
                        }

                        if loadingDevices && pairedDevices.isEmpty {
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text(SettingsL10n.tr("hosts.pairing.devices_loading"))
                                    .font(.system(size: 12))
                                    .foregroundStyle(.secondary)
                            }
                        } else if pairedDevices.isEmpty {
                            Text(SettingsL10n.tr("hosts.pairing.devices_empty"))
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                        } else {
                            ForEach(Array(pairedDevices.enumerated()), id: \.element.id) { idx, dev in
                                if idx > 0 { SettingsCardDivider(verticalPadding: 6) }
                                HStack(spacing: 10) {
                                    Image(systemName: deviceSymbol(for: dev.clientKind))
                                        .font(.system(size: 14))
                                        .foregroundStyle(Color.accentColor)
                                        .frame(width: 22)
                                    VStack(alignment: .leading, spacing: 2) {
                                        HStack(spacing: 6) {
                                            Text(dev.deviceName.isEmpty ? SettingsL10n.tr("hosts.pairing.unknown_device") : dev.deviceName)
                                                .font(.system(size: 12.5, weight: .medium))
                                            Text(dev.clientKind.uppercased())
                                                .font(.system(size: 9.5, weight: .semibold))
                                                .padding(.horizontal, 6)
                                                .padding(.vertical, 1)
                                                .background(Color.primary.opacity(0.08), in: Capsule())
                                                .foregroundStyle(.secondary)
                                        }
                                        Text(SettingsL10n.tr("hosts.pairing.devices_last_active", CommandCenterUtilities.formatRelativeUnix(dev.lastUsedAt)))
                                            .font(.system(size: 11))
                                            .foregroundStyle(.secondary)
                                    }
                                    Spacer(minLength: 8)
                                    Button(role: .destructive) {
                                        Task { await revokeDevice(dev) }
                                    } label: {
                                        Text(revokingTokenID == dev.tokenID
                                             ? SettingsL10n.tr("hosts.pairing.devices_revoking")
                                             : SettingsL10n.tr("hosts.pairing.devices_revoke"))
                                    }
                                    .controlSize(.small)
                                    .disabled(revokingTokenID == dev.tokenID)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // MARK: - Tab 3: Port Forwards (Overflow-Safe 2-Row Responsive Form — Fixes #31 #7!)

    private var tunnelsTabContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            if !model.connected {
                notConnectedCard(feature: SettingsL10n.tr("hosts.tab.tunnels"))
            } else {
                // Create Tunnel Card — clean 2-row responsive layout (ZERO overflow at 720pt or 520pt!)
                SettingsGroupedCard(padding: 14) {
                    VStack(alignment: .leading, spacing: 10) {
                        HStack {
                            Label(SettingsL10n.tr("hosts.tunnels.create_title"), systemImage: "arrow.left.arrow.right")
                                .font(.system(size: 13, weight: .semibold))
                            Spacer()
                            Button {
                                Task { await loadTunnels() }
                            } label: {
                                Image(systemName: "arrow.clockwise")
                                    .font(.system(size: 11.5))
                            }
                            .buttonStyle(.borderless)
                            .disabled(loadingTunnels)
                        }

                        // Row 1: Flexible port/host fields — never overflows horizontally!
                        HStack(alignment: .bottom, spacing: 8) {
                            styledTextField(
                                title: SettingsL10n.tr("hosts.tunnels.listen_port"),
                                placeholder: "8080",
                                text: $tunnelListenPort,
                                monospaced: true
                            )
                            .frame(minWidth: 74, maxWidth: 108)

                            Image(systemName: "arrow.right")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.secondary)
                                .padding(.bottom, 10)

                            styledTextField(
                                title: SettingsL10n.tr("hosts.tunnels.target_host"),
                                placeholder: "127.0.0.1",
                                text: $tunnelTargetHost,
                                monospaced: true
                            )
                            .frame(minWidth: 100, maxWidth: .infinity)

                            Text(":")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(.secondary)
                                .padding(.bottom, 8)

                            styledTextField(
                                title: SettingsL10n.tr("hosts.tunnels.target_port"),
                                placeholder: "3000",
                                text: $tunnelTargetPort,
                                monospaced: true
                            )
                            .frame(minWidth: 74, maxWidth: 108)
                        }

                        // Row 2: Action button cleanly aligned
                        HStack {
                            Spacer()
                            Button {
                                Task { await createTunnel() }
                            } label: {
                                HStack(spacing: 5) {
                                    if creatingTunnel {
                                        ProgressView().controlSize(.mini)
                                        Text(SettingsL10n.tr("hosts.tunnels.creating"))
                                    } else {
                                        Image(systemName: "plus")
                                        Text(SettingsL10n.tr("hosts.tunnels.create_btn"))
                                    }
                                }
                                .font(.system(size: 12, weight: .semibold))
                                .padding(.horizontal, 12)
                                .frame(height: 28)
                            }
                            .koreGlassButton(prominent: true)
                            .disabled(creatingTunnel)
                        }
                    }
                }
                .id("remote.tunnels")

                // Active Tunnels List
                SettingsGroupedCard(padding: 14) {
                    VStack(alignment: .leading, spacing: 10) {
                        Text(SettingsL10n.tr("hosts.tunnels.active_title", tunnels.count))
                            .font(.system(size: 13, weight: .semibold))
                            .contentTransition(reduceMotion ? .identity : .numericText(value: Double(tunnels.count)))

                        if tunnels.isEmpty {
                            Text(SettingsL10n.tr("hosts.tunnels.empty"))
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                        } else {
                            ForEach(Array(tunnels.enumerated()), id: \.element.id) { idx, tun in
                                if idx > 0 { SettingsCardDivider(verticalPadding: 6) }
                                HStack(spacing: 10) {
                                    Circle()
                                        .fill(tun.active ? Color(koreHex: 0x22C55E) : Color.secondary)
                                        .frame(width: 7, height: 7)
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("127.0.0.1:\(tun.listenPort) → \(tun.targetHost):\(tun.targetPort)")
                                            .font(.system(size: 12.5, weight: .medium, design: .monospaced))
                                            .lineLimit(1)
                                            .truncationMode(.middle)
                                        Text("TX \(CommandCenterUtilities.formatBytes(tun.bytesTx)) · RX \(CommandCenterUtilities.formatBytes(tun.bytesRx)) · \(tun.id)")
                                            .font(.system(size: 10.5, design: .monospaced))
                                            .foregroundStyle(.secondary)
                                            .lineLimit(1)
                                    }
                                    Spacer(minLength: 8)
                                    Button(SettingsL10n.tr("hosts.tunnels.close_btn"), role: .destructive) {
                                        Task { await closeTunnel(tun) }
                                    }
                                    .controlSize(.small)
                                    .disabled(closingTunnelID == tun.id)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // MARK: - Tab 4: Server Webhook Notification Rules

    private var notificationsTabContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            if !model.connected {
                notConnectedCard(feature: SettingsL10n.tr("hosts.tab.notifications"))
            } else {
                SettingsGroupedCard(padding: 14) {
                    VStack(alignment: .leading, spacing: 12) {
                        HStack {
                            Label(SettingsL10n.tr("hosts.notify.config_title"), systemImage: "bell.badge")
                                .font(.system(size: 13, weight: .semibold))
                            Spacer()
                            Button {
                                Task { await loadNotifyData() }
                            } label: {
                                Image(systemName: "arrow.clockwise")
                                    .font(.system(size: 11.5))
                            }
                            .buttonStyle(.borderless)
                            .disabled(loadingNotify)
                        }

                        Toggle(SettingsL10n.tr("hosts.notify.enable"), isOn: $notifyConfig.enabled)
                            .toggleStyle(.switch)
                            .font(.system(size: 12.5))

                        HStack(spacing: 12) {
                            Text(SettingsL10n.tr("hosts.notify.cooldown"))
                                .font(.system(size: 12.5))
                            Spacer()
                            SettingsNumericText(
                                text: "\(notifyConfig.cooldownSeconds)s",
                                value: Double(notifyConfig.cooldownSeconds),
                                font: .system(size: 12, design: .monospaced)
                            )
                            Stepper("", value: $notifyConfig.cooldownSeconds, in: 0...3600, step: 15)
                                .labelsHidden()
                                .controlSize(.small)
                        }

                        SettingsCardDivider(verticalPadding: 2)

                        // Trigger event toggles
                        VStack(alignment: .leading, spacing: 6) {
                            Text(SettingsL10n.tr("hosts.notify.triggers"))
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(.secondary)
                            HStack(spacing: 8) {
                                triggerChip(SettingsL10n.tr("hosts.notify.trigger_waiting"), color: .orange, isOn: $notifyConfig.events.waiting)
                                triggerChip(SettingsL10n.tr("hosts.notify.trigger_error"), color: .red, isOn: $notifyConfig.events.error)
                                triggerChip(SettingsL10n.tr("hosts.notify.trigger_done"), color: .green, isOn: $notifyConfig.events.done)
                            }
                        }

                        SettingsCardDivider(verticalPadding: 2)

                        // Quiet hours
                        Toggle(SettingsL10n.tr("hosts.notify.quiet_hours"), isOn: $notifyConfig.quietHours.enabled)
                            .toggleStyle(.switch)
                            .font(.system(size: 12.5))
                        if notifyConfig.quietHours.enabled {
                            HStack(spacing: 10) {
                                styledTextField(title: SettingsL10n.tr("hosts.notify.quiet_start"), placeholder: "23:00", text: $notifyConfig.quietHours.start, monospaced: true)
                                styledTextField(title: SettingsL10n.tr("hosts.notify.quiet_end"), placeholder: "08:00", text: $notifyConfig.quietHours.end, monospaced: true)
                            }
                        }

                        SettingsCardDivider(verticalPadding: 2)

                        // Channels list
                        Text(SettingsL10n.tr("hosts.notify.channels_title", notifyConfig.channels.count))
                            .font(.system(size: 12, weight: .semibold))

                        if notifyConfig.channels.isEmpty {
                            Text(SettingsL10n.tr("hosts.notify.channels_empty"))
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                        } else {
                            ForEach($notifyConfig.channels) { $ch in
                                HStack(spacing: 8) {
                                    Toggle("", isOn: $ch.enabled).labelsHidden().toggleStyle(.switch).controlSize(.small)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(ch.type.uppercased())
                                            .font(.system(size: 10, weight: .bold, design: .monospaced))
                                            .foregroundStyle(Color.accentColor)
                                        Text(ch.url)
                                            .font(.system(size: 11, design: .monospaced))
                                            .lineLimit(1)
                                            .truncationMode(.middle)
                                    }
                                    Spacer()
                                    Button(role: .destructive) {
                                        notifyConfig.channels.removeAll { $0.id == ch.id }
                                    } label: {
                                        Image(systemName: "trash").font(.system(size: 11))
                                    }
                                    .buttonStyle(.borderless)
                                }
                            }
                        }

                        // Add new channel
                        VStack(alignment: .leading, spacing: 8) {
                            HStack(spacing: 8) {
                                Picker("", selection: $newChannelType) {
                                    Text("Webhook").tag("webhook")
                                    Text("Slack").tag("slack")
                                    Text("Feishu").tag("feishu")
                                    Text("Discord").tag("discord")
                                }
                                .labelsHidden()
                                .pickerStyle(.menu)
                                .frame(width: 112)

                                TextField(SettingsL10n.tr("hosts.notify.channel_url"), text: $newChannelURL)
                                    .textFieldStyle(.roundedBorder)
                                    .font(.system(size: 11.5, design: .monospaced))

                                Button(SettingsL10n.tr("hosts.notify.channel_add")) {
                                    Task { await addNotifyChannel() }
                                }
                                .controlSize(.small)
                            }
                        }

                        HStack(spacing: 8) {
                            Button {
                                Task { await sendTestNotification() }
                            } label: {
                                Text(testingNotify ? SettingsL10n.tr("hosts.notify.testing") : SettingsL10n.tr("hosts.notify.test"))
                            }
                            .controlSize(.small)
                            .disabled(testingNotify)

                            Spacer()

                            Button {
                                Task { await saveNotifyConfig() }
                            } label: {
                                Text(savingNotify ? SettingsL10n.tr("hosts.notify.saving") : SettingsL10n.tr("hosts.notify.save"))
                                    .font(.system(size: 12, weight: .semibold))
                                    .padding(.horizontal, 10)
                                    .frame(height: 28)
                            }
                            .koreGlassButton(prominent: true)
                            .disabled(savingNotify)
                        }
                    }
                }

                // Recent Deliveries
                SettingsGroupedCard(padding: 14) {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(SettingsL10n.tr("hosts.notify.history_title", notifyHistory.count))
                            .font(.system(size: 12.5, weight: .semibold))
                        if notifyHistory.isEmpty {
                            Text(SettingsL10n.tr("hosts.notify.history_empty"))
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                        } else {
                            ForEach(notifyHistory.prefix(10)) { item in
                                HStack(spacing: 8) {
                                    Image(systemName: item.ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                                        .font(.system(size: 11))
                                        .foregroundStyle(item.ok ? .green : .red)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text("\(item.channelType.uppercased()) · \(item.title)")
                                            .font(.system(size: 11.5, weight: .medium))
                                            .lineLimit(1)
                                        Text(item.ok ? item.body : item.error)
                                            .font(.system(size: 10.5))
                                            .foregroundStyle(.secondary)
                                            .lineLimit(1)
                                    }
                                    Spacer()
                                    Text(CommandCenterUtilities.formatRelativeUnix(item.ts))
                                        .font(.system(size: 10.5))
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    private func triggerChip(_ title: String, color: Color, isOn: Binding<Bool>) -> some View {
        Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.18)) {
                isOn.wrappedValue.toggle()
            }
        } label: {
            HStack(spacing: 5) {
                Circle()
                    .fill(isOn.wrappedValue ? color : Color.secondary.opacity(0.35))
                    .frame(width: 7, height: 7)
                Text(title)
                    .font(.system(size: 11.5, weight: isOn.wrappedValue ? .semibold : .regular))
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .background(
                Capsule().fill(isOn.wrappedValue ? color.opacity(0.14) : Color.primary.opacity(0.05))
            )
            .overlay(
                Capsule().strokeBorder(isOn.wrappedValue ? color.opacity(0.38) : Color.primary.opacity(0.08), lineWidth: 0.6)
            )
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.96))
    }

    // MARK: - Shared UI Helpers

    private func notConnectedCard(feature: String) -> some View {
        emptyCard(
            icon: "wifi.slash",
            title: SettingsL10n.tr("hosts.center.disconnected"),
            subtitle: SettingsL10n.tr("hosts.notify.not_connected", feature)
        )
    }

    private func emptyCard(icon: String, title: String, subtitle: String) -> some View {
        SettingsGroupedCard(padding: 18) {
            HStack(spacing: 12) {
                Image(systemName: icon)
                    .font(.system(size: 20))
                    .foregroundStyle(.secondary)
                VStack(alignment: .leading, spacing: 3) {
                    Text(title)
                        .font(.system(size: 13, weight: .semibold))
                    Text(subtitle)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer(minLength: 0)
            }
        }
    }

    private func styledTextField(
        title: String,
        placeholder: String,
        text: Binding<String>,
        monospaced: Bool = false
    ) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(.secondary)
            TextField(placeholder, text: text)
                .textFieldStyle(.plain)
                .font(monospaced ? .system(size: 12, design: .monospaced) : .system(size: 12.5))
                .padding(.horizontal, 10)
                .frame(height: 32)
                .background(fieldBackground, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(fieldBorder(radius: 8))
        }
    }

    private func iconActionButton(symbol: String, tint: Color? = nil, helpText: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(tint ?? .secondary)
                .frame(width: 26, height: 26)
                .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.92))
        .help(helpText)
        .accessibilityLabel(helpText)
    }

    private func pillBadge(_ text: String, color: Color) -> some View {
        Text(text)
            .font(.system(size: 9.5, weight: .semibold))
            .foregroundStyle(color)
            .padding(.horizontal, 6)
            .padding(.vertical, 1.5)
            .background(color.opacity(0.15), in: Capsule())
    }

    private var fieldBackground: Color {
        colorScheme == .dark ? Color.white.opacity(0.065) : Color.white.opacity(0.85)
    }

    private func fieldBorder(radius: CGFloat) -> some View {
        RoundedRectangle(cornerRadius: radius, style: .continuous)
            .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.11) : Color.black.opacity(0.10), lineWidth: 0.6)
    }

    private func deviceSymbol(for clientKind: String) -> String {
        switch clientKind.lowercased() {
        case "ios": return "iphone"
        case "ipados": return "ipad"
        case "macos": return "laptopcomputer"
        case "web": return "globe"
        default: return "terminal"
        }
    }

    private func formattedVerifyCode(_ code: String) -> String {
        guard code.count == 6 else { return code }
        return "\(code.prefix(3)) \(code.suffix(3))"
    }

    private func formattedCountdown(_ secs: Int) -> String {
        String(format: "%d:%02d", secs / 60, secs % 60)
    }

    private func uptimeDescription(startedAt: String, uptimeS: UInt64?) -> String {
        if let uptimeS, uptimeS > 0 {
            let h = uptimeS / 3600
            let m = (uptimeS % 3600) / 60
            return "\(h)h \(m)m"
        }
        return startedAt.isEmpty ? "—" : startedAt
    }

    private func showToast(_ message: String, isError: Bool = false) {
        withAnimation(reduceMotion ? nil : .snappy(duration: 0.22)) {
            toastMessage = message
            toastIsError = isError
        }
    }

    // MARK: - Networking & Data Actions

    private func loadTabData(for tab: HostCommandCenterTab) async {
        guard model.connected else { return }
        switch tab {
        case .hosts:
            async let st: Void = loadServerStatus()
            async let peers: Void = loadClusterPeers()
            _ = await (st, peers)
        case .pairing:
            async let devs: Void = loadPairedDevices()
            async let rem: Void = loadRemoteStatus()
            _ = await (devs, rem)
        case .tunnels:
            await loadTunnels()
        case .notifications:
            await loadNotifyData()
        }
    }

    private func loadServerStatus() async {
        guard let api = model.objectAPI else { return }
        loadingStatus = true
        defer { loadingStatus = false }
        if let st = try? await api.serverStatus() {
            serverStatus = st
        }
    }

    private func refreshHostsList() {
        #if os(iOS)
        iosHostStore.reload()
        #else
        model.hosts = model.hostStore.list()
        #endif
    }

    private func beginAddHost() {
        editingHostID = nil
        formAddress = ""
        formName = ""
        formToken = ""
        formFingerprint = ""
        showFormToken = false
        showHostForm = true
    }

    private func beginEditHost(_ profile: KoreHostProfile) {
        editingHostID = profile.id
        formAddress = profile.primaryEndpoint ?? ""
        formName = profile.label
        formToken = ""
        formFingerprint = profile.tlsFingerprint ?? ""
        showFormToken = false
        showHostForm = true
    }

    private func saveHostForm() async {
        let trimmedAddress = formAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedAddress.isEmpty else {
            showToast(SettingsL10n.tr("hosts.toast.address_required"), isError: true)
            return
        }
        savingHost = true
        defer { savingHost = false }

        #if os(macOS)
        var draft: KoreHostDraft
        if let editID = editingHostID, let existing = model.host(id: editID) {
            draft = KoreHostDraft(editing: existing, hasSavedToken: model.hasSavedToken(editID))
            draft.address = trimmedAddress
            draft.name = formName.trimmingCharacters(in: .whitespacesAndNewlines)
            if !formToken.isEmpty { draft.token = formToken }
            draft.fingerprint = formFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        } else {
            draft = KoreHostDraft(address: trimmedAddress)
            draft.name = formName.trimmingCharacters(in: .whitespacesAndNewlines)
            draft.token = formToken
            draft.fingerprint = formFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        if let err = await model.save(draft) {
            showToast(err, isError: true)
            return
        }
        refreshHostsList()
        showHostForm = false
        let name = formName.isEmpty ? trimmedAddress : formName
        showToast(SettingsL10n.tr("hosts.toast.saved", name))
        #else
        do {
            let trimmedLabel = formName.trimmingCharacters(in: .whitespacesAndNewlines)
            let fp = formFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
            let saved: KoreHostProfile
            if trimmedAddress.lowercased().hasPrefix("kore://") {
                saved = try await iosHostStore.pair(
                    input: trimmedAddress,
                    address: nil,
                    fingerprint: fp.isEmpty ? nil : fp,
                    label: trimmedLabel.isEmpty ? nil : trimmedLabel
                )
            } else {
                let effectiveLabel = trimmedLabel.isEmpty ? (URL(string: trimmedAddress)?.host ?? trimmedAddress) : trimmedLabel
                saved = try iosHostStore.save(
                    id: editingHostID,
                    label: effectiveLabel,
                    endpoint: trimmedAddress,
                    fingerprint: fp.isEmpty ? nil : fp,
                    token: formToken.isEmpty ? nil : formToken
                )
            }
            showHostForm = false
            showToast(SettingsL10n.tr("hosts.toast.saved", saved.label))
            await iosHostStore.connect(model, to: saved)
        } catch {
            showToast(error.localizedDescription, isError: true)
        }
        #endif
    }

    private func connectHost(_ profile: KoreHostProfile) async {
        #if os(macOS)
        await model.connect(toHost: profile.id)
        if model.connected {
            showToast(SettingsL10n.tr("hosts.toast.switched", profile.label))
            syncSysinfoPoller()
            await loadTabData(for: selectedTab)
        } else if let err = model.hostErrors[profile.id] ?? model.error {
            showToast(err, isError: true)
        }
        #else
        await iosHostStore.connect(model, to: profile)
        if model.connected {
            showToast(SettingsL10n.tr("hosts.toast.switched", profile.label))
            syncSysinfoPoller()
            await loadTabData(for: selectedTab)
        } else if let err = model.error {
            showToast(err, isError: true)
        }
        #endif
    }

    private func disconnectHost(_ profile: KoreHostProfile) {
        #if os(macOS)
        model.disconnect(host: profile.id)
        #else
        model.disconnect()
        iosHostStore.didDisconnect()
        #endif
        showToast(SettingsL10n.tr("hosts.toast.disconnected", profile.label))
    }

    private func setDefaultHost(_ profile: KoreHostProfile) {
        #if os(macOS)
        try? model.hostStore.setDefault(id: profile.id)
        refreshHostsList()
        #else
        try? iosHostStore.store.setDefault(id: profile.id)
        iosHostStore.reload()
        #endif
        showToast(SettingsL10n.tr("hosts.toast.default_set", profile.label))
    }

    private func deleteHost(_ profile: KoreHostProfile) {
        #if os(macOS)
        model.removeHost(profile.id)
        refreshHostsList()
        #else
        try? iosHostStore.remove(id: profile.id)
        #endif
        showToast(SettingsL10n.tr("hosts.toast.deleted", profile.label))
    }

    private func probeAllLatencies() async {
        probingLatencies = true
        defer { probingLatencies = false }
        let profiles = savedHosts
        var updated: [String: Int] = [:]
        await withTaskGroup(of: (String, Int?).self) { group in
            for p in profiles {
                #if os(macOS)
                let tok = try? model.hostStore.token(forHostID: p.id)
                #else
                let tok = iosHostStore.token(for: p)
                #endif
                group.addTask {
                    let ms = await CommandCenterDaemonAPI.probeLatencyMs(for: p, token: tok)
                    return (p.id, ms)
                }
            }
            for await (id, ms) in group {
                if let ms { updated[id] = ms }
            }
        }
        hostLatencies.merge(updated) { _, new in new }
        showToast(SettingsL10n.tr("hosts.toast.probed", updated.count))
    }

    private func loadClusterPeers() async {
        guard let ep = resolvedEndpoint else { return }
        if let data = try? await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/peers"),
           let resp = try? JSONDecoder().decode(CommandCenterPeersResponse.self, from: data),
           let peers = resp.peers {
            clusterPeers = peers
        }
        if let data = try? await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/join-command"),
           let resp = try? JSONDecoder().decode(CommandCenterJoinResponse.self, from: data),
           let cmd = resp.command {
            joinCommand = cmd
        }
    }

    private func generatePairingSession() async {
        guard let ep = resolvedEndpoint else { return }
        generatingPair = true
        defer { generatingPair = false }
        do {
            let body: [String: Any] = ["ttl_s": pairTTL, "name": activeHostDisplayName]
            let data = try await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/pair", method: "POST", jsonBody: body)
            let session = try JSONDecoder().decode(CommandCenterPairSession.self, from: data)
            pairSession = session
            pairQRImage = KoreQRCodeRenderer.generateCGImage(from: session.uri)
            showToast(SettingsL10n.tr("hosts.toast.pair_generated"))
        } catch {
            showToast(error.localizedDescription, isError: true)
        }
    }

    private func loadPairedDevices() async {
        guard let ep = resolvedEndpoint else { return }
        loadingDevices = true
        defer { loadingDevices = false }
        if let data = try? await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/pair/devices"),
           let resp = try? JSONDecoder().decode(CommandCenterPairDevicesResponse.self, from: data),
           let devices = resp.devices {
            pairedDevices = devices
        }
    }

    private func revokeDevice(_ device: CommandCenterPairedDevice) async {
        guard let ep = resolvedEndpoint else { return }
        revokingTokenID = device.tokenID
        defer { revokingTokenID = nil }
        do {
            _ = try await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/pair/revoke", method: "POST", jsonBody: ["token_id": device.tokenID])
            pairedDevices.removeAll { $0.tokenID == device.tokenID }
            showToast(SettingsL10n.tr("hosts.toast.device_revoked", device.deviceName))
        } catch {
            showToast(error.localizedDescription, isError: true)
        }
    }

    private func loadRemoteStatus() async {
        guard let ep = resolvedEndpoint else { return }
        if let data = try? await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/remote/status"),
           let st = try? JSONDecoder().decode(CommandCenterRemoteStatus.self, from: data) {
            remoteStatus = st
        }
    }

    private func toggleRelay(start: Bool) async {
        guard let ep = resolvedEndpoint else { return }
        togglingRelay = true
        defer { togglingRelay = false }
        do {
            let path = start ? "/api/v2/remote/start" : "/api/v2/remote/stop"
            _ = try await CommandCenterDaemonAPI.request(endpoint: ep, path: path, method: "POST", jsonBody: [:])
            await loadRemoteStatus()
            showToast(SettingsL10n.tr(start ? "hosts.toast.relay_started" : "hosts.toast.relay_stopped"))
        } catch {
            showToast(error.localizedDescription, isError: true)
        }
    }

    private func loadTunnels() async {
        guard let ep = resolvedEndpoint else { return }
        loadingTunnels = true
        defer { loadingTunnels = false }
        if let data = try? await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/tunnels"),
           let resp = try? JSONDecoder().decode(CommandCenterTunnelsResponse.self, from: data),
           let list = resp.tunnels {
            tunnels = list
        }
    }

    private func createTunnel() async {
        guard let ep = resolvedEndpoint else { return }
        guard let lPort = Int(tunnelListenPort.trimmingCharacters(in: .whitespaces)), (1...65535).contains(lPort),
              let tPort = Int(tunnelTargetPort.trimmingCharacters(in: .whitespaces)), (1...65535).contains(tPort) else {
            showToast(SettingsL10n.tr("hosts.tunnels.invalid_port"), isError: true)
            return
        }
        let target = tunnelTargetHost.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "127.0.0.1" : tunnelTargetHost.trimmingCharacters(in: .whitespacesAndNewlines)
        creatingTunnel = true
        defer { creatingTunnel = false }
        do {
            let body: [String: Any] = ["listen_port": lPort, "target_host": target, "target_port": tPort]
            _ = try await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/tunnels", method: "POST", jsonBody: body)
            tunnelListenPort = ""
            tunnelTargetPort = ""
            await loadTunnels()
            showToast(SettingsL10n.tr("hosts.tunnels.created_toast", lPort, target, tPort))
        } catch {
            showToast(error.localizedDescription, isError: true)
        }
    }

    private func closeTunnel(_ tunnel: CommandCenterTunnel) async {
        guard let ep = resolvedEndpoint else { return }
        closingTunnelID = tunnel.id
        defer { closingTunnelID = nil }
        do {
            _ = try await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/tunnels/\(tunnel.id)", method: "DELETE")
            tunnels.removeAll { $0.id == tunnel.id }
            showToast(SettingsL10n.tr("hosts.tunnels.closed_toast", tunnel.id))
        } catch {
            showToast(error.localizedDescription, isError: true)
        }
    }

    private func loadNotifyData() async {
        guard let ep = resolvedEndpoint else { return }
        loadingNotify = true
        defer { loadingNotify = false }
        if let data = try? await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/config"),
           let env = try? JSONDecoder().decode(CommandCenterConfigEnvelope.self, from: data),
           let cfg = env.config?.notifications {
            notifyConfig = cfg
        }
        if let data = try? await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/notify/history"),
           let env = try? JSONDecoder().decode(CommandCenterNotifyHistoryEnvelope.self, from: data) {
            if let hist = env.history { notifyHistory = hist }
            if let cfg = env.config { notifyConfig = cfg }
        }
    }

    private func addNotifyChannel() async {
        let trimmed = newChannelURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, URL(string: trimmed)?.scheme?.hasPrefix("http") == true else {
            showToast(SettingsL10n.tr("hosts.toast.channel_invalid"), isError: true)
            return
        }
        let tok = newChannelToken.trimmingCharacters(in: .whitespacesAndNewlines)
        notifyConfig.channels.append(CommandCenterNotifyChannel(type: newChannelType, url: trimmed, enabled: true, token: tok.isEmpty ? nil : tok))
        newChannelURL = ""
        newChannelToken = ""
        showToast(SettingsL10n.tr("hosts.toast.channel_added"))
    }

    private func saveNotifyConfig() async {
        guard let ep = resolvedEndpoint else { return }
        savingNotify = true
        defer { savingNotify = false }
        do {
            let channelsPayload: [[String: Any]] = notifyConfig.channels.map { ch in
                var dict: [String: Any] = ["id": ch.id, "type": ch.type, "url": ch.url, "enabled": ch.enabled]
                if let t = ch.token, !t.isEmpty { dict["token"] = t }
                return dict
            }
            let body: [String: Any] = [
                "notifications": [
                    "enabled": notifyConfig.enabled,
                    "cooldown_s": notifyConfig.cooldownSeconds,
                    "quiet_hours": [
                        "enabled": notifyConfig.quietHours.enabled,
                        "start": notifyConfig.quietHours.start,
                        "end": notifyConfig.quietHours.end,
                    ],
                    "events": [
                        "waiting": notifyConfig.events.waiting,
                        "error": notifyConfig.events.error,
                        "done": notifyConfig.events.done,
                    ],
                    "channels": channelsPayload,
                ]
            ]
            _ = try await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/config", method: "POST", jsonBody: body)
            showToast(SettingsL10n.tr("hosts.notify.saved_toast"))
        } catch {
            showToast(error.localizedDescription, isError: true)
        }
    }

    private func sendTestNotification() async {
        guard let ep = resolvedEndpoint else { return }
        testingNotify = true
        defer { testingNotify = false }
        do {
            let body: [String: Any] = [
                "title": SettingsL10n.tr("settings.notifications.test.notif_title"),
                "body": SettingsL10n.tr("settings.notifications.test.notif_body"),
            ]
            _ = try await CommandCenterDaemonAPI.request(endpoint: ep, path: "/api/v2/notify/test", method: "POST", jsonBody: body)
            showToast(SettingsL10n.tr("hosts.notify.test_toast"))
            await loadNotifyData()
        } catch {
            showToast(error.localizedDescription, isError: true)
        }
    }
}

// MARK: - HostCommandCenterSheet (Thin Modal Wrapper Around KoreUnifiedHostsView)

/// Modal presentation wrapper around the single canonical `KoreUnifiedHostsView`.
/// Fixes `#30` #8: macOS minimum size lowered to `520×420` so sheets never clip compact windows.
struct HostCommandCenterSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var lang = SettingsLanguageStore.shared
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    var initialTab: HostCommandCenterTab = .hosts
    var onClose: (() -> Void)? = nil

    private var isCompactLayout: Bool {
        #if os(iOS)
        return horizontalSizeClass == .compact
        #else
        return false
        #endif
    }

    private var activeHostDisplayName: String {
        if let label = model.host?.label, !label.isEmpty { return label }
        if let hostname = model.host?.hostname, !hostname.isEmpty { return hostname }
        return model.connected
            ? SettingsL10n.tr("hosts.center.connected_fallback")
            : SettingsL10n.tr("hosts.center.disconnected")
    }

    var body: some View {
        ZStack {
            LuminousGlassBackdrop(intensity: 1.0, ignoresSafeArea: true)

            VStack(spacing: 0) {
                headerBar
                Divider().overlay(theme.divider)
                ScrollView {
                    KoreUnifiedHostsView(
                        model: model,
                        initialTab: initialTab,
                        embeddedInSettings: false
                    )
                    .padding(.horizontal, isCompactLayout ? 14 : 20)
                    .padding(.top, 14)
                    .padding(.bottom, 24)
                }
                .koreScrollEdgeSoft(.vertical)
            }
        }
        .id("host-sheet-lang-\(lang.resolvedLanguageCode)")
        #if os(macOS)
        .frame(minWidth: 520, idealWidth: 720, maxWidth: 860, minHeight: 420, idealHeight: 600, maxHeight: 780)
        #endif
    }

    private var headerBar: some View {
        HStack(spacing: 12) {
            ZStack {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(Color.accentColor.opacity(colorScheme == .dark ? 0.20 : 0.13))
                Image(systemName: "network")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Color.accentColor)
            }
            .frame(width: 34, height: 34)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 8) {
                    Text(SettingsL10n.tr("hosts.center.title"))
                        .font(.system(size: 15.5, weight: .semibold))
                        .foregroundStyle(theme.primaryText)

                    HStack(spacing: 5) {
                        Circle()
                            .fill(model.connected ? Color(koreHex: 0x22C55E) : Color.secondary.opacity(0.55))
                            .frame(width: 6.5, height: 6.5)
                        Text(activeHostDisplayName)
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(theme.secondaryText)
                            .lineLimit(1)
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(
                        (colorScheme == .dark ? Color.white.opacity(0.07) : Color.black.opacity(0.05)),
                        in: Capsule()
                    )
                }

                if !isCompactLayout {
                    Text(SettingsL10n.tr("hosts.center.subtitle"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(theme.secondaryText)
                        .lineLimit(1)
                }
            }

            Spacer(minLength: 6)

            Button {
                if let onClose { onClose() } else { dismiss() }
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 12, weight: .semibold))
                    .frame(width: 28, height: 28)
            }
            .koreGlassButton()
            .accessibilityLabel(SettingsL10n.tr("hosts.center.close"))
        }
        .padding(.horizontal, isCompactLayout ? 14 : 20)
        .padding(.top, isCompactLayout ? 14 : 16)
        .padding(.bottom, 12)
    }
}
