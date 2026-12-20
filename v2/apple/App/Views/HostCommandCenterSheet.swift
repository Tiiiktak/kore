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

// MARK: - Tab Definition

enum HostCommandCenterTab: String, CaseIterable, Identifiable, Sendable {
    case hosts
    case pairing
    case tunnels
    case notifications

    var id: String { rawValue }

    var title: String {
        switch self {
        case .hosts: return "主机列表"
        case .pairing: return "配对与设备"
        case .tunnels: return "端口转发"
        case .notifications: return "通知规则"
        }
    }

    var shortTitle: String {
        switch self {
        case .hosts: return "主机"
        case .pairing: return "配对"
        case .tunnels: return "转发"
        case .notifications: return "通知"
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
        deviceName = (try? c.decode(String.self, forKey: .deviceName)) ?? "Unknown Device"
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

    init(id: String = "ch_\(UUID().uuidString.prefix(8).lowercased())",
         type: String = "webhook",
         url: String,
         enabled: Bool = true,
         token: String? = nil) {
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

// MARK: - CoreImage QR Generator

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

// MARK: - Cross-Platform Helpers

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
        if delta < 60 { return "刚刚" }
        if delta < 3600 { return "\(delta / 60) 分钟前" }
        if delta < 86_400 { return "\(delta / 3600) 小时前" }
        return "\(delta / 86_400) 天前"
    }

    static func formatRelativeDate(_ date: Date?) -> String {
        guard let date else { return "从未连接" }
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

// MARK: - HostCommandCenterSheet

/// Native 4-Tab Liquid Glass Host Command Center mirroring Web's
/// `HostManagerModal.tsx`, `HostRelayTab.tsx`, and `HostNotifyTab.tsx`.
///
/// Tabs:
/// 1. **主机列表 (Hosts)**: Saved Direct/HTTPS/SSH/Mosh/Relay hosts, live latency,
///    Switch/Connect, inline Add/Edit, Set Default, Delete, plus Cluster Peers & `--join`.
/// 2. **配对与设备 (Pairing & Devices)**: `POST /api/v2/pair` CoreImage QR generator,
///    6-digit verify code, live countdown, copy `kore://pair?...`, `GET /api/v2/pair/devices`,
///    and 1-click `POST /api/v2/pair/revoke`.
/// 3. **端口转发 (Port Forwards)**: `GET /api/v2/tunnels`, quick Create Forward form
///    (`POST /api/v2/tunnels`), live TX/RX traffic, and 1-click Close.
/// 4. **通知规则 (Notifications)**: Live config editor (`GET/POST /api/v2/config`) for
///    Webhook channels, quiet hours, trigger states (Waiting / Error / Done),
///    `POST /api/v2/notify/test`, and delivery history (`GET /api/v2/notify/history`).
struct HostCommandCenterSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    #if os(iOS)
    @ObservedObject private var iosHostStore = IOSHostStore.shared
    #endif

    var onClose: (() -> Void)? = nil

    @State private var selectedTab: HostCommandCenterTab
    @Namespace private var tabNamespace

    // Feedback banner
    @State private var toastMessage: String?
    @State private var toastIsError: Bool = false

    // Tab 1 — Hosts & Cluster Peers
    @State private var hostLatencies: [String: Int] = [:]
    @State private var showHostForm: Bool = false
    @State private var editingHostID: String? = nil
    @State private var formAddress: String = ""
    @State private var formName: String = ""
    @State private var formToken: String = ""
    @State private var formFingerprint: String = ""
    @State private var showFormToken: Bool = false
    @State private var savingHost: Bool = false
    @State private var hostPendingDelete: KoreHostProfile? = nil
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

    // Tab 4 — Notifications
    @State private var notifyConfig = CommandCenterNotifyConfig()
    @State private var notifyHistory: [CommandCenterNotifyHistoryEntry] = []
    @State private var loadingNotify: Bool = false
    @State private var savingNotify: Bool = false
    @State private var testingNotify: Bool = false
    @State private var newChannelType: String = "webhook"
    @State private var newChannelURL: String = ""
    @State private var newChannelToken: String = ""

    init(initialTab: HostCommandCenterTab = .hosts, onClose: (() -> Void)? = nil) {
        self._selectedTab = State(initialValue: initialTab)
        self.onClose = onClose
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
        return model.connected ? "已连接主机" : "未连接"
    }

    var body: some View {
        ZStack {
            LuminousGlassBackdrop(intensity: 1.0, ignoresSafeArea: true)

            VStack(spacing: 0) {
                headerBar
                tabBar
                if let toastMessage {
                    toastBanner(message: toastMessage, isError: toastIsError)
                        .transition(.move(edge: .top).combined(with: .opacity))
                        .padding(.horizontal, isCompactLayout ? 14 : 20)
                        .padding(.top, 8)
                }

                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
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
                    .padding(.horizontal, isCompactLayout ? 14 : 20)
                    .padding(.top, 14)
                    .padding(.bottom, 24)
                }
                .koreScrollEdgeSoft(.vertical)
            }
        }
        #if os(macOS)
        .frame(minWidth: 660, idealWidth: 740, maxWidth: 860, minHeight: 540, idealHeight: 620, maxHeight: 780)
        #endif
        .task(id: selectedTab) {
            if selectedTab == .hosts {
                refreshHostsList()
            }
            await loadTabData(for: selectedTab)
        }
        .alert(
            "删除主机「\(hostPendingDelete?.label ?? "")」？",
            isPresented: Binding(
                get: { hostPendingDelete != nil },
                set: { if !$0 { hostPendingDelete = nil } }
            ),
            presenting: hostPendingDelete
        ) { profile in
            Button("取消", role: .cancel) {}
            Button("删除主机", role: .destructive) {
                deleteHost(profile)
            }
        } message: { _ in
            Text("仅移除本地配置与 Keychain 令牌，远程主机上正在运行的终端会话不受影响。")
        }
    }

    // MARK: - Header & Liquid Glass 4-Tab Bar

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
                    Text("主机与网络中心")
                        .font(.system(size: 16, weight: .semibold))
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
                    Text("管理多协议主机、单次配对二维码与设备、TCP 端口转发与事件推送规则")
                        .font(.system(size: 11.5))
                        .foregroundStyle(theme.secondaryText)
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
            .accessibilityLabel("关闭主机与网络中心")
        }
        .padding(.horizontal, isCompactLayout ? 14 : 20)
        .padding(.top, isCompactLayout ? 14 : 18)
        .padding(.bottom, 10)
    }

    private var tabBar: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 4) {
                ForEach(HostCommandCenterTab.allCases) { tab in
                    let isSelected = selectedTab == tab
                    Button {
                        withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                            selectedTab = tab
                        }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: tab.systemImage)
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(isSelected ? Color.accentColor : theme.secondaryText)
                            Text(isCompactLayout ? tab.shortTitle : tab.title)
                                .font(.system(size: 12.5, weight: isSelected ? .semibold : .medium))
                                .foregroundStyle(isSelected ? theme.primaryText : theme.secondaryText)
                                .lineLimit(1)
                        }
                        .padding(.horizontal, isCompactLayout ? 11 : 13)
                        .frame(height: 30)
                        .background {
                            if isSelected {
                                Capsule()
                                    .fill(Color.accentColor.opacity(colorScheme == .dark ? 0.20 : 0.14))
                                    .overlay(Capsule().strokeBorder(Color.accentColor.opacity(0.35), lineWidth: 0.5))
                                    .matchedGeometryEffect(id: "host-cc-active-tab", in: tabNamespace)
                            }
                        }
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(3)
            .background(ShellColors.fieldSurface(colorScheme), in: Capsule())
            .overlay(Capsule().strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5))
            .padding(.horizontal, isCompactLayout ? 14 : 20)
        }
        .padding(.bottom, 6)
    }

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
            in: RoundedRectangle(cornerRadius: 12, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder((isError ? Color.red : Color.green).opacity(0.32), lineWidth: 0.8)
        )
    }

    // MARK: - Tab 1: 主机列表 (Hosts)

    private var hostsTabContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            // Top action bar
            HStack(spacing: 8) {
                Text("已保存主机 (\(savedHosts.count))")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)

                Spacer()

                KoreGlassContainer(spacing: 6) {
                    HStack(spacing: 6) {
                        Button {
                            Task { await probeAllLatencies() }
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "waveform.path.ecg")
                                    .font(.system(size: 11))
                                Text("测速")
                                    .font(.system(size: 11.5, weight: .medium))
                            }
                            .padding(.horizontal, 10)
                            .frame(height: 28)
                        }
                        .koreGlassButton()

                        Button {
                            withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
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
                                Text("添加主机")
                                    .font(.system(size: 11.5, weight: .semibold))
                            }
                            .padding(.horizontal, 11)
                            .frame(height: 28)
                        }
                        .koreGlassButton(prominent: true)
                    }
                }
            }

            // Inline Add / Edit Host Form
            if showHostForm {
                inlineHostEditorCard
                    .transition(.opacity.combined(with: .move(edge: .top)))
            }

            // Saved Hosts List
            if savedHosts.isEmpty {
                emptyCard(
                    icon: "server.rack",
                    title: "还没有保存任何主机",
                    subtitle: "支持 Direct HTTP/HTTPS、SSH、Mosh、Outbound Relay 与 kore://pair 一键配对链接。",
                    ctaTitle: "添加第一台主机"
                ) {
                    withAnimation { beginAddHost() }
                }
            } else {
                VStack(spacing: 10) {
                    ForEach(savedHosts) { profile in
                        hostRowCard(profile)
                    }
                }
            }

            // Daemon Cluster Peers & --join box (when connected)
            if model.connected {
                clusterPeersCard
            }
        }
    }

    private var inlineHostEditorCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Label(editingHostID == nil ? "添加新主机" : "编辑主机配置", systemImage: editingHostID == nil ? "plus.circle.fill" : "pencil.circle.fill")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(theme.primaryText)
                Spacer()
                Button("收起") {
                    withAnimation {
                        showHostForm = false
                        editingHostID = nil
                    }
                }
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(theme.secondaryText)
                .buttonStyle(.plain)
            }

            VStack(alignment: .leading, spacing: 10) {
                styledTextField(
                    title: "主机地址 / 配对 URI",
                    placeholder: "https://host:8198, ssh://user@host, mosh://..., relay://..., kore://pair?...",
                    text: $formAddress,
                    monospaced: true
                )

                if isCompactLayout {
                    styledTextField(title: "备注名称 (可选)", placeholder: "例如：Studio / GPU 节点", text: $formName)
                    tokenInputField
                } else {
                    HStack(spacing: 10) {
                        styledTextField(title: "备注名称 (可选)", placeholder: "例如：Studio / GPU 节点", text: $formName)
                        tokenInputField
                    }
                }

                if !formAddress.trimmingCharacters(in: .whitespaces).lowercased().hasPrefix("kore://") {
                    styledTextField(
                        title: "TLS SHA-256 指纹 (可选)",
                        placeholder: "sha256:...",
                        text: $formFingerprint,
                        monospaced: true
                    )
                }
            }

            HStack(spacing: 10) {
                Spacer()
                Button("取消") {
                    withAnimation {
                        showHostForm = false
                        editingHostID = nil
                    }
                }
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(theme.secondaryText)
                .padding(.horizontal, 12)
                .frame(height: 30)
                .background(fieldBackground, in: Capsule())
                .buttonStyle(.plain)

                Button {
                    Task { await saveHostForm() }
                } label: {
                    HStack(spacing: 6) {
                        if savingHost { ProgressView().controlSize(.mini) }
                        Text(editingHostID == nil ? "保存并连接" : "保存修改")
                            .font(.system(size: 12, weight: .semibold))
                    }
                    .foregroundStyle(.white)
                    .padding(.horizontal, 14)
                    .frame(height: 30)
                    .background(Color.accentColor, in: Capsule())
                }
                .buttonStyle(.plain)
                .disabled(savingHost || formAddress.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(14)
        .modifier(CommandCenterCardSurface(cornerRadius: 16, scheme: colorScheme))
    }

    private var tokenInputField: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(editingHostID != nil ? "访问令牌 (留空保持不变)" : "访问令牌 (Bearer Token)")
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(theme.secondaryText)
            HStack(spacing: 6) {
                Group {
                    if showFormToken {
                        TextField("输入 Daemon Token", text: $formToken)
                    } else {
                        SecureField("输入 Daemon Token", text: $formToken)
                    }
                }
                .textFieldStyle(.plain)
                .font(.system(size: 12, design: .monospaced))
                #if os(iOS)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                #endif

                Button {
                    showFormToken.toggle()
                } label: {
                    Image(systemName: showFormToken ? "eye.slash" : "eye")
                        .font(.system(size: 11.5))
                        .foregroundStyle(theme.secondaryText)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 10)
            .frame(height: 32)
            .background(fieldBackground, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .overlay(fieldBorder(radius: 9))
        }
    }

    private func hostRowCard(_ profile: KoreHostProfile) -> some View {
        let isActive = activeHostID == profile.id && model.connected
        let isConnecting = model.connectingHostID == profile.id
        let isPooled = model.hostPool.state(for: profile.id) == .connected
        let failure = model.hostErrors[profile.id]
        let transport = CommandCenterUtilities.transportLabel(for: profile)
        let transportColor = CommandCenterUtilities.transportTint(transport)
        let latency = isActive ? (model.terminalRTTms ?? hostLatencies[profile.id]) : hostLatencies[profile.id]

        return VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .center, spacing: 10) {
                // Status dot / spinner
                Group {
                    if isConnecting {
                        ProgressView().controlSize(.mini)
                    } else {
                        Circle()
                            .fill(
                                isActive ? Color(koreHex: 0x22C55E) :
                                isPooled ? Color(koreHex: 0x22C55E).opacity(0.65) :
                                failure != nil ? Color(koreHex: 0xEF4444) :
                                Color.secondary.opacity(0.45)
                            )
                            .frame(width: 8, height: 8)
                    }
                }
                .frame(width: 14, height: 14)

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(profile.label)
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(theme.primaryText)
                            .lineLimit(1)

                        Text(transport)
                            .font(.system(size: 9.5, weight: .bold, design: .monospaced))
                            .foregroundStyle(transportColor)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(transportColor.opacity(colorScheme == .dark ? 0.18 : 0.12), in: Capsule())

                        if profile.isDefault {
                            HStack(spacing: 2) {
                                Image(systemName: "star.fill")
                                    .font(.system(size: 8.5))
                                Text("默认")
                                    .font(.system(size: 9.5, weight: .semibold))
                            }
                            .foregroundStyle(Color(koreHex: 0xF59E0B))
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Color(koreHex: 0xF59E0B).opacity(0.14), in: Capsule())
                        }

                        if let latency {
                            Text("\(latency)ms")
                                .font(.system(size: 10, weight: .medium, design: .monospaced))
                                .foregroundStyle(latency < 80 ? Color(koreHex: 0x22C55E) : (latency < 200 ? Color(koreHex: 0xF59E0B) : Color(koreHex: 0xEF4444)))
                                .monospacedDigit()
                        }
                    }

                    Text("\(profile.primaryEndpoint ?? "—") · \(CommandCenterUtilities.formatRelativeDate(profile.lastConnectedAt))")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(theme.secondaryText)
                        .lineLimit(1)
                }

                Spacer(minLength: 4)

                // Action buttons
                HStack(spacing: 6) {
                    if isActive {
                        Button {
                            disconnectHost(profile)
                        } label: {
                            Text("断开")
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundStyle(theme.secondaryText)
                                .padding(.horizontal, 10)
                                .frame(height: 26)
                                .background(fieldBackground, in: Capsule())
                        }
                        .buttonStyle(.plain)
                    } else {
                        Button {
                            Task { await connectHost(profile) }
                        } label: {
                            Text(isConnecting ? "连接中…" : "切换连接")
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 10)
                                .frame(height: 26)
                                .background(Color.accentColor, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .disabled(isConnecting)
                    }

                    if !profile.isDefault {
                        iconActionButton(symbol: "star", helpText: "设为默认主机") {
                            setDefaultHost(profile)
                        }
                    }

                    iconActionButton(symbol: "pencil", helpText: "编辑主机") {
                        withAnimation { beginEditHost(profile) }
                    }

                    iconActionButton(symbol: "trash", tint: Color(koreHex: 0xEF4444), helpText: "删除主机") {
                        hostPendingDelete = profile
                    }
                }
            }

            if let failure, !failure.isEmpty {
                HStack(spacing: 5) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 10))
                    Text(failure)
                        .font(.system(size: 11))
                        .lineLimit(2)
                }
                .foregroundStyle(Color(koreHex: 0xF59E0B))
                .padding(.leading, 24)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .modifier(CommandCenterCardSurface(
            cornerRadius: 15,
            scheme: colorScheme,
            accentBorder: isActive ? Color(koreHex: 0x22C55E).opacity(0.45) : nil
        ))
    }

    private var clusterPeersCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label("集群联邦节点 (\(clusterPeers.count))", systemImage: "point.3.connected.trianglepath.dotted")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(theme.primaryText)
                Spacer()
                Button {
                    Task { await loadClusterPeers() }
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11))
                        .foregroundStyle(theme.secondaryText)
                }
                .buttonStyle(.plain)
            }

            if !joinCommand.isEmpty {
                HStack(spacing: 8) {
                    Text(joinCommand)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(theme.secondaryText)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .frame(maxWidth: .infinity, alignment: .leading)

                    Button {
                        CommandCenterUtilities.copyToClipboard(joinCommand)
                        copiedJoin = true
                        showToast("已复制集群接入命令 (--join)")
                        Task {
                            try? await Task.sleep(nanoseconds: 1_800_000_000)
                            copiedJoin = false
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: copiedJoin ? "checkmark" : "doc.on.doc")
                                .font(.system(size: 10.5))
                            Text(copiedJoin ? "已复制" : "复制 --join")
                                .font(.system(size: 11, weight: .medium))
                        }
                        .foregroundStyle(theme.primaryText)
                        .padding(.horizontal, 9)
                        .frame(height: 24)
                        .background(fieldBackground, in: Capsule())
                    }
                    .buttonStyle(.plain)
                }
                .padding(9)
                .background(fieldBackground, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }

            if !clusterPeers.isEmpty {
                VStack(spacing: 6) {
                    ForEach(clusterPeers) { peer in
                        HStack(spacing: 8) {
                            Circle()
                                .fill(Color(koreHex: 0x22C55E))
                                .frame(width: 6.5, height: 6.5)
                            Text(peer.label.isEmpty ? (peer.hostname.isEmpty ? peer.nodeIP : peer.hostname) : peer.label)
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(theme.primaryText)
                            Text(peer.nodeIP)
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(theme.tertiaryText)
                            Spacer()
                            Text("\(peer.sessions) 会话 · \(CommandCenterUtilities.formatRelativeUnix(peer.lastSeen))")
                                .font(.system(size: 10.5, design: .monospaced))
                                .foregroundStyle(theme.secondaryText)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 7)
                        .background(fieldBackground, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    }
                }
            }
        }
        .padding(14)
        .modifier(CommandCenterCardSurface(cornerRadius: 16, scheme: colorScheme))
    }

    // MARK: - Tab 2: 配对与设备 (Pairing & Devices)

    private var pairingTabContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            if model.activeEndpoint == nil {
                notConnectedCard(feature: "生成配对二维码与管理已配对设备")
            } else {
                // QR Pairing Generator Card
                VStack(alignment: .leading, spacing: 12) {
                    HStack(alignment: .top, spacing: 10) {
                        VStack(alignment: .leading, spacing: 3) {
                            Label("生成单次配对二维码 (POST /api/v2/pair)", systemImage: "qrcode")
                                .font(.system(size: 13.5, weight: .semibold))
                                .foregroundStyle(theme.primaryText)
                            Text("新设备扫码或粘贴 kore://pair 链接后通过 /api/v2/pair/claim 换取独立设备令牌。")
                                .font(.system(size: 11.5))
                                .foregroundStyle(theme.secondaryText)
                        }
                        Spacer(minLength: 4)
                    }

                    HStack(spacing: 8) {
                        Picker("有效期", selection: $pairTTL) {
                            Text("5 分钟").tag(300)
                            Text("15 分钟").tag(900)
                            Text("30 分钟").tag(1800)
                        }
                        .labelsHidden()
                        .pickerStyle(.segmented)
                        .frame(maxWidth: 220)

                        Spacer(minLength: 4)

                        Button {
                            Task { await generatePairingSession() }
                        } label: {
                            HStack(spacing: 6) {
                                if generatingPair {
                                    ProgressView().controlSize(.mini)
                                } else {
                                    Image(systemName: "qrcode.viewfinder")
                                        .font(.system(size: 12, weight: .semibold))
                                }
                                Text(generatingPair ? "生成中…" : (pairSession == nil ? "生成配对二维码" : "重新生成"))
                                    .font(.system(size: 12, weight: .semibold))
                            }
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14)
                            .frame(height: 32)
                            .background(Color.accentColor, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .disabled(generatingPair)
                    }

                    if let session = pairSession {
                        Divider().opacity(0.4)

                        let layoutContent = Group {
                            if let qr = pairQRImage {
                                VStack(spacing: 6) {
                                    Image(decorative: qr, scale: 1.0)
                                        .interpolation(.none)
                                        .resizable()
                                        .scaledToFit()
                                        .frame(width: 156, height: 156)
                                        .padding(10)
                                        .background(Color.white, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                        .shadow(color: .black.opacity(0.14), radius: 8, y: 3)
                                    Text("使用 Kore iOS / macOS 扫码")
                                        .font(.system(size: 10.5))
                                        .foregroundStyle(theme.tertiaryText)
                                }
                            }

                            VStack(alignment: .leading, spacing: 10) {
                                // 6-digit verify code + live countdown (strictly active while session exists)
                                HStack(spacing: 8) {
                                    HStack(spacing: 5) {
                                        Image(systemName: "checkmark.shield.fill")
                                            .font(.system(size: 11.5))
                                        Text("核验码 \(session.verifyCode)")
                                            .font(.system(size: 13, weight: .bold, design: .monospaced))
                                            .monospacedDigit()
                                    }
                                    .foregroundStyle(Color(koreHex: 0x22C55E))
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 5)
                                    .background(Color(koreHex: 0x22C55E).opacity(0.14), in: Capsule())

                                    TimelineView(.periodic(from: .now, by: 1)) { context in
                                        let nowSec = UInt64(max(0, context.date.timeIntervalSince1970))
                                        let remain = session.expiresAt > nowSec ? Int(session.expiresAt - nowSec) : 0
                                        let expired = remain <= 0
                                        let countdownText = expired
                                            ? "已过期，请重新生成"
                                            : String(format: "剩余 %02d:%02d", remain / 60, remain % 60)
                                        Text(countdownText)
                                            .font(.system(size: 11, weight: .semibold, design: .monospaced))
                                            .monospacedDigit()
                                            .foregroundStyle(expired ? Color(koreHex: 0xEF4444) : theme.secondaryText)
                                            .padding(.horizontal, 9)
                                            .padding(.vertical, 5)
                                            .background(
                                                (expired ? Color.red.opacity(0.14) : fieldBackground),
                                                in: Capsule()
                                            )
                                    }
                                }

                                // Copyable kore://pair?... URI box
                                VStack(alignment: .leading, spacing: 6) {
                                    Text("配对 URI (kore://pair)")
                                        .font(.system(size: 10.5, weight: .medium))
                                        .foregroundStyle(theme.tertiaryText)

                                    HStack(alignment: .top, spacing: 8) {
                                        Text(session.uri)
                                            .font(.system(size: 11, design: .monospaced))
                                            .foregroundStyle(theme.primaryText)
                                            .textSelection(.enabled)
                                            .lineLimit(3)
                                            .frame(maxWidth: .infinity, alignment: .leading)

                                        Button {
                                            CommandCenterUtilities.copyToClipboard(session.uri)
                                            copiedPairURI = true
                                            showToast("已复制 kore://pair URI")
                                            Task {
                                                try? await Task.sleep(nanoseconds: 1_800_000_000)
                                                copiedPairURI = false
                                            }
                                        } label: {
                                            HStack(spacing: 4) {
                                                Image(systemName: copiedPairURI ? "checkmark" : "doc.on.doc")
                                                    .font(.system(size: 11))
                                                Text(copiedPairURI ? "已复制" : "复制 URI")
                                                    .font(.system(size: 11.5, weight: .semibold))
                                            }
                                            .foregroundStyle(.white)
                                            .padding(.horizontal, 10)
                                            .frame(height: 28)
                                            .background(Color.accentColor, in: Capsule())
                                        }
                                        .buttonStyle(.plain)
                                    }
                                    .padding(10)
                                    .background(fieldBackground, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                    .overlay(fieldBorder(radius: 10))
                                }

                                // Code & TLS pin metadata
                                HStack(spacing: 12) {
                                    Text("一次性配对码: \(session.code)")
                                        .font(.system(size: 10.5, design: .monospaced))
                                        .foregroundStyle(theme.secondaryText)
                                        .lineLimit(1)
                                    if let fp = session.tlsFingerprint, !fp.isEmpty {
                                        Text("TLS Pin: \(fp.prefix(20))…")
                                            .font(.system(size: 10.5, design: .monospaced))
                                            .foregroundStyle(theme.tertiaryText)
                                            .lineLimit(1)
                                    }
                                }
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }

                        if isCompactLayout {
                            VStack(alignment: .center, spacing: 14) { layoutContent }
                        } else {
                            HStack(alignment: .top, spacing: 16) { layoutContent }
                        }
                    }
                }
                .padding(16)
                .modifier(CommandCenterCardSurface(cornerRadius: 16, scheme: colorScheme))

                // Paired Devices List (`GET /api/v2/pair/devices` + `POST /api/v2/pair/revoke`)
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Label("已配对设备 (\(pairedDevices.count))", systemImage: "iphone.and.arrow.forward")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(theme.primaryText)
                        Spacer()
                        Button {
                            Task { await loadPairedDevices() }
                        } label: {
                            HStack(spacing: 4) {
                                if loadingDevices {
                                    ProgressView().controlSize(.mini)
                                } else {
                                    Image(systemName: "arrow.clockwise")
                                        .font(.system(size: 11))
                                }
                                Text("刷新")
                                    .font(.system(size: 11.5, weight: .medium))
                            }
                            .foregroundStyle(theme.secondaryText)
                        }
                        .buttonStyle(.plain)
                        .disabled(loadingDevices)
                    }

                    if pairedDevices.isEmpty {
                        Text(loadingDevices ? "正在加载已配对设备…" : "暂无已配对客户端设备")
                            .font(.system(size: 12))
                            .foregroundStyle(theme.secondaryText)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 22)
                            .background(fieldBackground, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    } else {
                        VStack(spacing: 8) {
                            ForEach(pairedDevices) { device in
                                HStack(spacing: 10) {
                                    Image(systemName: deviceSymbol(for: device.clientKind))
                                        .font(.system(size: 15))
                                        .foregroundStyle(Color.accentColor)
                                        .frame(width: 28, height: 28)
                                        .background(Color.accentColor.opacity(0.12), in: RoundedRectangle(cornerRadius: 8, style: .continuous))

                                    VStack(alignment: .leading, spacing: 3) {
                                        HStack(spacing: 6) {
                                            Text(device.deviceName)
                                                .font(.system(size: 13, weight: .semibold))
                                                .foregroundStyle(theme.primaryText)
                                                .lineLimit(1)

                                            Text(device.clientKind.uppercased())
                                                .font(.system(size: 9.5, weight: .bold, design: .monospaced))
                                                .foregroundStyle(theme.secondaryText)
                                                .padding(.horizontal, 5)
                                                .padding(.vertical, 1.5)
                                                .background(fieldBackground, in: Capsule())

                                            ForEach(device.scope.prefix(3), id: \.self) { sc in
                                                Text(sc)
                                                    .font(.system(size: 9.5, design: .monospaced))
                                                    .foregroundStyle(Color(koreHex: 0x3B82F6))
                                                    .padding(.horizontal, 5)
                                                    .padding(.vertical, 1.5)
                                                    .background(Color(koreHex: 0x3B82F6).opacity(0.14), in: Capsule())
                                            }
                                        }

                                        Text("\(device.tokenID) · 创建于 \(CommandCenterUtilities.formatRelativeUnix(device.createdAt)) · 最近使用 \(CommandCenterUtilities.formatRelativeUnix(device.lastUsedAt))")
                                            .font(.system(size: 10.5, design: .monospaced))
                                            .foregroundStyle(theme.tertiaryText)
                                            .lineLimit(1)
                                    }

                                    Spacer(minLength: 4)

                                    Button {
                                        Task { await revokeDevice(device) }
                                    } label: {
                                        HStack(spacing: 4) {
                                            if revokingTokenID == device.tokenID {
                                                ProgressView().controlSize(.mini)
                                            } else {
                                                Image(systemName: "xmark.shield")
                                                    .font(.system(size: 11))
                                            }
                                            Text("吊销")
                                                .font(.system(size: 11.5, weight: .semibold))
                                        }
                                        .foregroundStyle(Color(koreHex: 0xEF4444))
                                        .padding(.horizontal, 10)
                                        .frame(height: 26)
                                        .background(Color(koreHex: 0xEF4444).opacity(0.12), in: Capsule())
                                    }
                                    .buttonStyle(.plain)
                                    .disabled(revokingTokenID == device.tokenID)
                                }
                                .padding(.horizontal, 12)
                                .padding(.vertical, 9)
                                .background(fieldBackground, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .overlay(fieldBorder(radius: 12))
                            }
                        }
                    }
                }
                .padding(16)
                .modifier(CommandCenterCardSurface(cornerRadius: 16, scheme: colorScheme))

                // Outbound Relay Quick Status Bar (mirrors HostRelayTab)
                if let remoteStatus {
                    HStack(spacing: 10) {
                        Image(systemName: remoteStatus.connected == true ? "wifi" : "wifi.slash")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(remoteStatus.connected == true ? Color(koreHex: 0x22C55E) : theme.secondaryText)

                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: 6) {
                                Text("Outbound Relay")
                                    .font(.system(size: 12.5, weight: .semibold))
                                    .foregroundStyle(theme.primaryText)
                                Text(remoteStatus.connected == true ? "已连接" : (remoteStatus.running == true ? "重连中" : "未运行"))
                                    .font(.system(size: 10, weight: .semibold))
                                    .foregroundStyle(remoteStatus.connected == true ? Color(koreHex: 0x22C55E) : theme.secondaryText)
                                    .padding(.horizontal, 6)
                                    .padding(.vertical, 2)
                                    .background(fieldBackground, in: Capsule())
                            }
                            Text(remoteStatus.effectiveURL ?? remoteStatus.lanURL ?? "—")
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(theme.secondaryText)
                                .lineLimit(1)
                        }

                        Spacer()

                        Button {
                            Task { await toggleRelay(start: remoteStatus.running != true) }
                        } label: {
                            HStack(spacing: 4) {
                                if togglingRelay { ProgressView().controlSize(.mini) }
                                Text(remoteStatus.running == true ? "停止 Relay" : "启动 Relay")
                                    .font(.system(size: 11.5, weight: .semibold))
                            }
                            .foregroundStyle(remoteStatus.running == true ? theme.primaryText : .white)
                            .padding(.horizontal, 12)
                            .frame(height: 28)
                            .background(
                                remoteStatus.running == true ? fieldBackground : Color.accentColor,
                                in: Capsule()
                            )
                        }
                        .buttonStyle(.plain)
                        .disabled(togglingRelay)
                    }
                    .padding(14)
                    .modifier(CommandCenterCardSurface(cornerRadius: 15, scheme: colorScheme))
                }
            }
        }
    }

    // MARK: - Tab 3: 端口转发 (Port Forwards)

    private var tunnelsTabContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            if model.activeEndpoint == nil {
                notConnectedCard(feature: "创建与管理 TCP 端口转发隧道")
            } else {
                // Quick Create Forward Form
                VStack(alignment: .leading, spacing: 11) {
                    Label("新建端口转发 (POST /api/v2/tunnels)", systemImage: "plus.circle")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(theme.primaryText)

                    if isCompactLayout {
                        VStack(spacing: 8) {
                            HStack(spacing: 8) {
                                styledTextField(title: "本地监听端口", placeholder: "8080 (0=自动)", text: $tunnelListenPort, monospaced: true)
                                styledTextField(title: "目标端口", placeholder: "3000", text: $tunnelTargetPort, monospaced: true)
                            }
                            styledTextField(title: "目标主机", placeholder: "127.0.0.1", text: $tunnelTargetHost, monospaced: true)
                            createTunnelButton
                                .frame(maxWidth: .infinity)
                        }
                    } else {
                        HStack(alignment: .bottom, spacing: 8) {
                            styledTextField(title: "监听端口", placeholder: "8080", text: $tunnelListenPort, monospaced: true)
                                .frame(width: 110)
                            styledTextField(title: "目标主机", placeholder: "127.0.0.1", text: $tunnelTargetHost, monospaced: true)
                            styledTextField(title: "目标端口", placeholder: "3000", text: $tunnelTargetPort, monospaced: true)
                                .frame(width: 110)
                            createTunnelButton
                        }
                    }
                }
                .padding(15)
                .modifier(CommandCenterCardSurface(cornerRadius: 16, scheme: colorScheme))

                // Active Tunnels List
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Label("活跃端口转发 (\(tunnels.count))", systemImage: "arrow.left.arrow.right")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(theme.primaryText)
                        Spacer()
                        Button {
                            Task { await loadTunnels() }
                        } label: {
                            HStack(spacing: 4) {
                                if loadingTunnels {
                                    ProgressView().controlSize(.mini)
                                } else {
                                    Image(systemName: "arrow.clockwise")
                                        .font(.system(size: 11))
                                }
                                Text("刷新流量")
                                    .font(.system(size: 11.5, weight: .medium))
                            }
                            .foregroundStyle(theme.secondaryText)
                        }
                        .buttonStyle(.plain)
                        .disabled(loadingTunnels)
                    }

                    if tunnels.isEmpty {
                        Text(loadingTunnels ? "正在读取隧道列表…" : "暂无活跃端口转发规则")
                            .font(.system(size: 12))
                            .foregroundStyle(theme.secondaryText)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 24)
                            .background(fieldBackground, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    } else {
                        VStack(spacing: 8) {
                            ForEach(tunnels) { tun in
                                HStack(spacing: 10) {
                                    Text(tun.active ? "运行中" : "已停")
                                        .font(.system(size: 10, weight: .semibold))
                                        .foregroundStyle(tun.active ? Color(koreHex: 0x22C55E) : theme.secondaryText)
                                        .padding(.horizontal, 7)
                                        .padding(.vertical, 3)
                                        .background(
                                            (tun.active ? Color(koreHex: 0x22C55E).opacity(0.15) : fieldBackground),
                                            in: Capsule()
                                        )

                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(":\(tun.listenPort) → \(tun.targetHost):\(tun.targetPort)")
                                            .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                                            .foregroundStyle(theme.primaryText)
                                            .monospacedDigit()
                                        HStack(spacing: 8) {
                                            if !tun.nodeIP.isEmpty {
                                                Text(tun.nodeIP)
                                                    .font(.system(size: 10.5, design: .monospaced))
                                                    .foregroundStyle(theme.tertiaryText)
                                            }
                                            Text("↑ \(CommandCenterUtilities.formatBytes(tun.bytesTx)) / ↓ \(CommandCenterUtilities.formatBytes(tun.bytesRx))")
                                                .font(.system(size: 10.5, design: .monospaced))
                                                .foregroundStyle(theme.secondaryText)
                                                .monospacedDigit()
                                        }
                                    }

                                    Spacer(minLength: 4)

                                    Button {
                                        Task { await closeTunnel(tun) }
                                    } label: {
                                        HStack(spacing: 4) {
                                            if closingTunnelID == tun.id {
                                                ProgressView().controlSize(.mini)
                                            } else {
                                                Image(systemName: "xmark")
                                                    .font(.system(size: 10.5, weight: .semibold))
                                            }
                                            Text("关闭")
                                                .font(.system(size: 11.5, weight: .semibold))
                                        }
                                        .foregroundStyle(Color(koreHex: 0xEF4444))
                                        .padding(.horizontal, 10)
                                        .frame(height: 26)
                                        .background(Color(koreHex: 0xEF4444).opacity(0.12), in: Capsule())
                                    }
                                    .buttonStyle(.plain)
                                    .disabled(closingTunnelID == tun.id)
                                }
                                .padding(.horizontal, 12)
                                .padding(.vertical, 10)
                                .background(fieldBackground, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .overlay(fieldBorder(radius: 12))
                            }
                        }
                    }
                }
                .padding(16)
                .modifier(CommandCenterCardSurface(cornerRadius: 16, scheme: colorScheme))
            }
        }
    }

    private var createTunnelButton: some View {
        Button {
            Task { await createTunnel() }
        } label: {
            HStack(spacing: 5) {
                if creatingTunnel {
                    ProgressView().controlSize(.mini)
                } else {
                    Image(systemName: "plus")
                        .font(.system(size: 11, weight: .bold))
                }
                Text("创建转发")
                    .font(.system(size: 12, weight: .semibold))
            }
            .foregroundStyle(.white)
            .padding(.horizontal, 14)
            .frame(height: 32)
            .background(Color.accentColor, in: Capsule())
        }
        .buttonStyle(.plain)
        .disabled(creatingTunnel || tunnelTargetPort.trimmingCharacters(in: .whitespaces).isEmpty)
    }

    // MARK: - Tab 4: 通知规则 (Notifications)

    private var notificationsTabContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            if model.activeEndpoint == nil {
                notConnectedCard(feature: "编辑 Webhook 通知规则与发送测试推送")
            } else {
                // Master Switch + Test Button
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 10) {
                        Toggle(isOn: $notifyConfig.enabled) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("启用事件推送通知")
                                    .font(.system(size: 13.5, weight: .semibold))
                                    .foregroundStyle(theme.primaryText)
                                Text("当终端或 Agent 进入以下触发状态时推送至已启用的 Webhook 渠道。")
                                    .font(.system(size: 11))
                                    .foregroundStyle(theme.secondaryText)
                            }
                        }
                        .toggleStyle(.switch)

                        Spacer(minLength: 6)
                    }

                    // Trigger States (Waiting / Error / Done)
                    VStack(alignment: .leading, spacing: 6) {
                        Text("触发状态")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(theme.secondaryText)

                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 120), spacing: 8)], alignment: .leading, spacing: 8) {
                            triggerStateToggle(
                                title: "等待输入 (Waiting)",
                                color: Color(koreHex: 0xF59E0B),
                                isOn: $notifyConfig.events.waiting
                            )
                            triggerStateToggle(
                                title: "运行异常 (Error)",
                                color: Color(koreHex: 0xEF4444),
                                isOn: $notifyConfig.events.error
                            )
                            triggerStateToggle(
                                title: "任务完成 (Done)",
                                color: Color(koreHex: 0x22C55E),
                                isOn: $notifyConfig.events.done
                            )
                        }
                    }

                    // Quiet Hours & Cooldown
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 12) {
                            Toggle("免打扰时段 (Quiet Hours)", isOn: $notifyConfig.quietHours.enabled)
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(theme.primaryText)
                                .toggleStyle(.switch)

                            Spacer()

                            HStack(spacing: 6) {
                                Text("冷却")
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(theme.secondaryText)
                                Stepper("\(notifyConfig.cooldownSeconds)s", value: $notifyConfig.cooldownSeconds, in: 5...600, step: 15)
                                    .font(.system(size: 11.5, design: .monospaced))
                                    .monospacedDigit()
                            }
                        }

                        if notifyConfig.quietHours.enabled {
                            HStack(spacing: 10) {
                                styledTextField(title: "开始时间", placeholder: "23:00", text: $notifyConfig.quietHours.start, monospaced: true)
                                styledTextField(title: "结束时间", placeholder: "08:00", text: $notifyConfig.quietHours.end, monospaced: true)
                            }
                        }
                    }
                    .padding(11)
                    .background(fieldBackground, in: RoundedRectangle(cornerRadius: 11, style: .continuous))

                    // Save & Send Test Actions
                    HStack(spacing: 10) {
                        Button {
                            Task { await saveNotifyConfig() }
                        } label: {
                            HStack(spacing: 5) {
                                if savingNotify {
                                    ProgressView().controlSize(.mini)
                                } else {
                                    Image(systemName: "checkmark.circle")
                                        .font(.system(size: 12))
                                }
                                Text("保存规则")
                                    .font(.system(size: 12, weight: .semibold))
                            }
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14)
                            .frame(height: 32)
                            .background(Color.accentColor, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .disabled(savingNotify)

                        Button {
                            Task { await sendTestNotification() }
                        } label: {
                            HStack(spacing: 5) {
                                if testingNotify {
                                    ProgressView().controlSize(.mini)
                                } else {
                                    Image(systemName: "paperplane.fill")
                                        .font(.system(size: 11))
                                }
                                Text("发送测试通知")
                                    .font(.system(size: 12, weight: .semibold))
                            }
                            .foregroundStyle(theme.primaryText)
                            .padding(.horizontal, 13)
                            .frame(height: 32)
                            .background(fieldBackground, in: Capsule())
                            .overlay(Capsule().strokeBorder(theme.divider, lineWidth: 0.8))
                        }
                        .buttonStyle(.plain)
                        .disabled(testingNotify)

                        Spacer()
                    }
                }
                .padding(16)
                .modifier(CommandCenterCardSurface(cornerRadius: 16, scheme: colorScheme))

                // Webhook / Channel Editor
                VStack(alignment: .leading, spacing: 10) {
                    Label("推送渠道与 Webhook URL (\(notifyConfig.channels.count))", systemImage: "link.badge.plus")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(theme.primaryText)

                    if isCompactLayout {
                        VStack(spacing: 8) {
                            channelTypePicker
                            styledTextField(title: "Webhook / 推送地址", placeholder: "https://hooks.example.com/...", text: $newChannelURL, monospaced: true)
                            styledTextField(title: "Token / Secret (可选)", placeholder: "可选 Bearer Token", text: $newChannelToken, monospaced: true)
                            addChannelButton.frame(maxWidth: .infinity)
                        }
                    } else {
                        HStack(alignment: .bottom, spacing: 8) {
                            channelTypePicker.frame(width: 112)
                            styledTextField(title: "Webhook / 推送地址", placeholder: "https://hooks.example.com/...", text: $newChannelURL, monospaced: true)
                            styledTextField(title: "Token (可选)", placeholder: "Bearer Token", text: $newChannelToken, monospaced: true)
                                .frame(width: 135)
                            addChannelButton
                        }
                    }

                    if notifyConfig.channels.isEmpty {
                        Text("尚未配置 Webhook 或推送渠道")
                            .font(.system(size: 12))
                            .foregroundStyle(theme.secondaryText)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 16)
                            .background(fieldBackground, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                    } else {
                        VStack(spacing: 7) {
                            ForEach($notifyConfig.channels) { $channel in
                                HStack(spacing: 9) {
                                    Toggle("", isOn: $channel.enabled)
                                        .labelsHidden()
                                        .toggleStyle(.switch)
                                        .controlSize(.mini)
                                        .onChange(of: channel.enabled) { _, _ in
                                            Task { await saveNotifyConfig() }
                                        }

                                    Text(channel.type.uppercased())
                                        .font(.system(size: 9.5, weight: .bold, design: .monospaced))
                                        .foregroundStyle(Color(koreHex: 0x3B82F6))
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(Color(koreHex: 0x3B82F6).opacity(0.14), in: Capsule())

                                    Text(channel.url)
                                        .font(.system(size: 11.5, design: .monospaced))
                                        .foregroundStyle(theme.primaryText)
                                        .lineLimit(1)
                                        .truncationMode(.middle)
                                        .frame(maxWidth: .infinity, alignment: .leading)

                                    iconActionButton(symbol: "trash", tint: Color(koreHex: 0xEF4444), helpText: "移除渠道") {
                                        notifyConfig.channels.removeAll { $0.id == channel.id }
                                        Task { await saveNotifyConfig() }
                                    }
                                }
                                .padding(.horizontal, 11)
                                .padding(.vertical, 8)
                                .background(fieldBackground, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                .overlay(fieldBorder(radius: 11))
                            }
                        }
                    }
                }
                .padding(16)
                .modifier(CommandCenterCardSurface(cornerRadius: 16, scheme: colorScheme))

                // Delivery History
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("最近推送记录 (\(notifyHistory.count))")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(theme.secondaryText)
                        Spacer()
                        Button {
                            Task { await loadNotifyData() }
                        } label: {
                            HStack(spacing: 4) {
                                if loadingNotify { ProgressView().controlSize(.mini) }
                                else { Image(systemName: "arrow.clockwise").font(.system(size: 11)) }
                                Text("刷新")
                                    .font(.system(size: 11.5))
                            }
                            .foregroundStyle(theme.secondaryText)
                        }
                        .buttonStyle(.plain)
                    }

                    if notifyHistory.isEmpty {
                        Text("暂无推送历史记录")
                            .font(.system(size: 11.5))
                            .foregroundStyle(theme.tertiaryText)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 14)
                    } else {
                        VStack(spacing: 6) {
                            ForEach(notifyHistory.prefix(15)) { entry in
                                HStack(spacing: 8) {
                                    Circle()
                                        .fill(entry.ok ? Color(koreHex: 0x22C55E) : Color(koreHex: 0xEF4444))
                                        .frame(width: 6.5, height: 6.5)
                                    Text(entry.channelType)
                                        .font(.system(size: 10.5, design: .monospaced))
                                        .foregroundStyle(theme.secondaryText)
                                    Text(entry.title.isEmpty ? (entry.body.isEmpty ? entry.event : entry.body) : entry.title)
                                        .font(.system(size: 11.5))
                                        .foregroundStyle(theme.primaryText)
                                        .lineLimit(1)
                                    Spacer()
                                    if !entry.ok {
                                        Text(entry.error.isEmpty ? "HTTP \(entry.statusCode)" : entry.error)
                                            .font(.system(size: 10, design: .monospaced))
                                            .foregroundStyle(Color(koreHex: 0xEF4444))
                                            .lineLimit(1)
                                            .frame(maxWidth: 160, alignment: .trailing)
                                    }
                                    Text(CommandCenterUtilities.formatRelativeUnix(entry.ts))
                                        .font(.system(size: 10.5))
                                        .foregroundStyle(theme.tertiaryText)
                                }
                                .padding(.horizontal, 10)
                                .padding(.vertical, 7)
                                .background(fieldBackground, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                            }
                        }
                    }
                }
                .padding(14)
                .modifier(CommandCenterCardSurface(cornerRadius: 16, scheme: colorScheme))
            }
        }
    }

    private func triggerStateToggle(title: String, color: Color, isOn: Binding<Bool>) -> some View {
        Button {
            isOn.wrappedValue.toggle()
        } label: {
            HStack(spacing: 5) {
                Circle()
                    .fill(isOn.wrappedValue ? color : Color.secondary.opacity(0.4))
                    .frame(width: 7, height: 7)
                Text(title)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(isOn.wrappedValue ? theme.primaryText : theme.secondaryText)
                    .lineLimit(1)
            }
            .padding(.horizontal, 10)
            .frame(height: 30)
            .background(
                isOn.wrappedValue ? color.opacity(colorScheme == .dark ? 0.18 : 0.12) : fieldBackground,
                in: Capsule()
            )
            .overlay(
                Capsule()
                    .strokeBorder(isOn.wrappedValue ? color.opacity(0.45) : theme.divider, lineWidth: 0.8)
            )
        }
        .buttonStyle(.plain)
    }

    private var channelTypePicker: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("类型")
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(theme.secondaryText)
            Picker("类型", selection: $newChannelType) {
                Text("Webhook").tag("webhook")
                Text("飞书").tag("feishu")
                Text("钉钉").tag("dingtalk")
                Text("如流").tag("infoflow")
                Text("Bark").tag("bark")
                Text("ntfy").tag("ntfy")
            }
            .labelsHidden()
            .frame(height: 32)
            .padding(.horizontal, 6)
            .background(fieldBackground, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .overlay(fieldBorder(radius: 9))
        }
    }

    private var addChannelButton: some View {
        Button {
            Task { await addNotifyChannel() }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "plus")
                    .font(.system(size: 11, weight: .bold))
                Text("添加")
                    .font(.system(size: 12, weight: .semibold))
            }
            .foregroundStyle(.white)
            .padding(.horizontal, 13)
            .frame(height: 32)
            .background(Color.accentColor, in: Capsule())
        }
        .buttonStyle(.plain)
        .disabled(savingNotify || newChannelURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
    }

    // MARK: - Shared Subviews

    private func notConnectedCard(feature: String) -> some View {
        emptyCard(
            icon: "bolt.horizontal.circle",
            title: "尚未连接到 Kore 主机",
            subtitle: "请先在「主机列表」标签连接一台远程或本地主机，然后即可\(feature)。",
            ctaTitle: "前往主机列表"
        ) {
            withAnimation { selectedTab = .hosts }
        }
    }

    private func emptyCard(
        icon: String,
        title: String,
        subtitle: String,
        ctaTitle: String,
        action: @escaping () -> Void
    ) -> some View {
        VStack(spacing: 10) {
            Image(systemName: icon)
                .font(.system(size: 28, weight: .light))
                .foregroundStyle(theme.tertiaryText)
            Text(title)
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(theme.primaryText)
            Text(subtitle)
                .font(.system(size: 12))
                .foregroundStyle(theme.secondaryText)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 420)
            Button(action: action) {
                Text(ctaTitle)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 16)
                    .frame(height: 32)
                    .background(Color.accentColor, in: Capsule())
            }
            .buttonStyle(.plain)
            .padding(.top, 4)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 36)
        .padding(.horizontal, 16)
        .modifier(CommandCenterCardSurface(cornerRadius: 18, scheme: colorScheme))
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
                .foregroundStyle(theme.secondaryText)
            TextField(placeholder, text: text)
                .textFieldStyle(.plain)
                .font(.system(size: 12, design: monospaced ? .monospaced : .default))
                #if os(iOS)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                #endif
                .padding(.horizontal, 10)
                .frame(height: 32)
                .background(fieldBackground, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .overlay(fieldBorder(radius: 9))
        }
    }

    private func iconActionButton(
        symbol: String,
        tint: Color? = nil,
        helpText: String,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(tint ?? theme.secondaryText)
                .frame(width: 26, height: 26)
                .background(fieldBackground, in: Circle())
        }
        .buttonStyle(.plain)
        .help(helpText)
        .accessibilityLabel(helpText)
    }

    private var fieldBackground: Color {
        colorScheme == .dark ? Color.white.opacity(0.06) : Color.black.opacity(0.045)
    }

    private func fieldBorder(radius: CGFloat) -> some View {
        RoundedRectangle(cornerRadius: radius, style: .continuous)
            .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.09), lineWidth: 0.7)
    }

    private func deviceSymbol(for clientKind: String) -> String {
        switch clientKind.lowercased() {
        case "ios", "iphone": return "iphone"
        case "ipad", "ipados": return "ipad"
        case "macos", "mac": return "laptopcomputer"
        case "web": return "globe"
        case "cli": return "terminal"
        default: return "desktopcomputer"
        }
    }

    private func showToast(_ message: String, isError: Bool = false) {
        withAnimation(.easeOut(duration: 0.2)) {
            toastMessage = message
            toastIsError = isError
        }
    }

    // MARK: - Tab Data Loaders & Actions

    private func loadTabData(for tab: HostCommandCenterTab) async {
        switch tab {
        case .hosts:
            refreshHostsList()
            await probeAllLatencies()
            await loadClusterPeers()
        case .pairing:
            await loadPairedDevices()
            await loadRemoteStatus()
        case .tunnels:
            await loadTunnels()
        case .notifications:
            await loadNotifyData()
        }
    }

    private func refreshHostsList() {
        #if os(iOS)
        iosHostStore.reload()
        #else
        model.reloadHosts()
        #endif
    }

    private func beginAddHost() {
        editingHostID = nil
        formAddress = ""
        formName = ""
        formToken = ""
        formFingerprint = ""
        showHostForm = true
    }

    private func beginEditHost(_ profile: KoreHostProfile) {
        editingHostID = profile.id
        formAddress = profile.primaryEndpoint ?? ""
        formName = profile.label
        formToken = ""
        formFingerprint = profile.tlsFingerprint ?? ""
        showHostForm = true
    }

    private func saveHostForm() async {
        let addr = formAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !addr.isEmpty else { return }
        savingHost = true
        defer { savingHost = false }

        #if os(iOS)
        do {
            if addr.lowercased().hasPrefix("kore://") {
                let saved = try await iosHostStore.pair(
                    input: addr,
                    address: nil,
                    fingerprint: nil,
                    label: formName.isEmpty ? nil : formName
                )
                await iosHostStore.connect(model, to: saved)
                showToast("已配对并连接主机「\(saved.label)」")
            } else {
                let labelTrimmed = formName.trimmingCharacters(in: .whitespacesAndNewlines)
                let fallbackName: String
                if case .success(let classified) = KoreHostAddress.classify(addr) {
                    fallbackName = classified.suggestedName
                } else {
                    fallbackName = "Kore Host"
                }
                let tok = formToken.trimmingCharacters(in: .whitespacesAndNewlines)
                let tokenArg: String? = (editingHostID != nil && tok.isEmpty) ? nil : tok
                let saved = try iosHostStore.save(
                    id: editingHostID,
                    label: labelTrimmed.isEmpty ? fallbackName : labelTrimmed,
                    endpoint: addr,
                    fingerprint: formFingerprint.isEmpty ? nil : formFingerprint,
                    token: tokenArg,
                    makeDefault: editingHostID == nil
                )
                if editingHostID == nil || editingHostID == activeHostID {
                    await iosHostStore.connect(model, to: saved)
                }
                showToast(editingHostID == nil ? "已添加并连接「\(saved.label)」" : "已更新「\(saved.label)」")
            }
            withAnimation {
                showHostForm = false
                editingHostID = nil
            }
        } catch {
            showToast(error.localizedDescription, isError: true)
        }
        #else
        var draft = KoreHostDraft(address: addr, editingID: editingHostID)
        draft.name = formName.trimmingCharacters(in: .whitespacesAndNewlines)
        draft.token = formToken.trimmingCharacters(in: .whitespacesAndNewlines)
        draft.fingerprint = formFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        if let editingHostID {
            draft.hasSavedToken = model.hasSavedToken(editingHostID)
        }
        if let err = await model.save(draft) {
            showToast(err, isError: true)
        } else {
            showToast(editingHostID == nil ? "主机已保存并开始连接" : "主机配置已更新")
            withAnimation {
                showHostForm = false
                editingHostID = nil
            }
        }
        #endif
    }

    private func connectHost(_ profile: KoreHostProfile) async {
        #if os(iOS)
        await iosHostStore.connect(model, to: profile)
        if model.connected {
            showToast("已切换到主机「\(profile.label)」")
        } else if let err = model.error {
            showToast(err, isError: true)
        }
        #else
        await model.connect(toHost: profile.id)
        if model.connected {
            showToast("已切换到主机「\(profile.label)」")
        } else if let err = model.hostErrors[profile.id] ?? model.error {
            showToast(err, isError: true)
        }
        #endif
    }

    private func disconnectHost(_ profile: KoreHostProfile) {
        #if os(iOS)
        model.disconnect()
        iosHostStore.didDisconnect()
        #else
        model.disconnect(host: profile.id)
        #endif
        showToast("已断开主机「\(profile.label)」")
    }

    private func setDefaultHost(_ profile: KoreHostProfile) {
        #if os(iOS)
        try? iosHostStore.store.setDefault(id: profile.id)
        iosHostStore.reload()
        #else
        try? model.hostStore.setDefault(id: profile.id)
        model.reloadHosts()
        #endif
        showToast("已将「\(profile.label)」设为默认主机")
    }

    private func deleteHost(_ profile: KoreHostProfile) {
        #if os(iOS)
        if activeHostID == profile.id {
            model.disconnect()
            iosHostStore.didDisconnect()
        }
        try? iosHostStore.remove(id: profile.id)
        #else
        model.removeHost(profile.id)
        #endif
        showToast("已删除主机「\(profile.label)」")
    }

    private func probeAllLatencies() async {
        let targets: [(profile: KoreHostProfile, token: String?)] = savedHosts.map { profile in
            let tok: String?
            #if os(iOS)
            tok = iosHostStore.token(for: profile)
            #else
            tok = try? model.hostStore.token(forHostID: profile.id)
            #endif
            return (profile, tok)
        }
        await withTaskGroup(of: (String, Int?).self) { group in
            for target in targets {
                group.addTask {
                    let rtt = await CommandCenterDaemonAPI.probeLatencyMs(for: target.profile, token: target.token)
                    return (target.profile.id, rtt)
                }
            }
            for await (id, rtt) in group {
                if let rtt {
                    hostLatencies[id] = rtt
                }
            }
        }
    }

    private func loadClusterPeers() async {
        guard let endpoint = model.activeEndpoint else { return }
        if let peersData = try? await CommandCenterDaemonAPI.request(endpoint: endpoint, path: "/api/v2/peers"),
           let decoded = try? JSONDecoder().decode(CommandCenterPeersResponse.self, from: peersData) {
            clusterPeers = decoded.peers ?? []
        }
        if let joinData = try? await CommandCenterDaemonAPI.request(endpoint: endpoint, path: "/api/v2/join"),
           let decoded = try? JSONDecoder().decode(CommandCenterJoinResponse.self, from: joinData),
           let cmd = decoded.command {
            joinCommand = cmd
        }
    }

    // MARK: Pairing & Devices API

    private func generatePairingSession() async {
        guard let endpoint = model.activeEndpoint else { return }
        generatingPair = true
        defer { generatingPair = false }

        let payload: [String: Any] = ["ttl_s": pairTTL]

        do {
            let data = try await CommandCenterDaemonAPI.request(
                endpoint: endpoint,
                path: "/api/v2/pair",
                method: "POST",
                jsonBody: payload
            )
            let session = try JSONDecoder().decode(CommandCenterPairSession.self, from: data)
            pairSession = session
            pairQRImage = KoreQRCodeRenderer.generateCGImage(from: session.uri, scale: 10)
            showToast("已生成单次配对二维码（\(max(1, Int(session.ttlSeconds / 60))) 分钟有效）")
        } catch {
            showToast("生成配对二维码失败：\(error.localizedDescription)", isError: true)
        }
    }

    private func loadPairedDevices() async {
        guard let endpoint = model.activeEndpoint else { return }
        loadingDevices = true
        defer { loadingDevices = false }

        do {
            let data = try await CommandCenterDaemonAPI.request(endpoint: endpoint, path: "/api/v2/pair/devices")
            let decoded = try JSONDecoder().decode(CommandCenterPairDevicesResponse.self, from: data)
            pairedDevices = decoded.devices ?? []
        } catch {
            showToast("加载已配对设备失败：\(error.localizedDescription)", isError: true)
        }
    }

    private func revokeDevice(_ device: CommandCenterPairedDevice) async {
        guard let endpoint = model.activeEndpoint else { return }
        revokingTokenID = device.tokenID
        defer { revokingTokenID = nil }

        do {
            _ = try await CommandCenterDaemonAPI.request(
                endpoint: endpoint,
                path: "/api/v2/pair/revoke",
                method: "POST",
                jsonBody: ["token_id": device.tokenID]
            )
            pairedDevices.removeAll { $0.tokenID == device.tokenID }
            showToast("已吊销设备「\(device.deviceName)」")
        } catch {
            showToast("吊销设备失败：\(error.localizedDescription)", isError: true)
        }
    }

    private func loadRemoteStatus() async {
        guard let endpoint = model.activeEndpoint else { return }
        if let data = try? await CommandCenterDaemonAPI.request(endpoint: endpoint, path: "/api/v2/remote/status"),
           let decoded = try? JSONDecoder().decode(CommandCenterRemoteStatus.self, from: data) {
            remoteStatus = decoded
        }
    }

    private func toggleRelay(start: Bool) async {
        guard let endpoint = model.activeEndpoint else { return }
        togglingRelay = true
        defer { togglingRelay = false }

        do {
            let data = try await CommandCenterDaemonAPI.request(
                endpoint: endpoint,
                path: start ? "/api/v2/remote/start" : "/api/v2/remote/stop",
                method: "POST",
                jsonBody: [:]
            )
            remoteStatus = try? JSONDecoder().decode(CommandCenterRemoteStatus.self, from: data)
            showToast(start ? "Outbound Relay 已启动" : "Outbound Relay 已停止")
        } catch {
            showToast("切换 Relay 失败：\(error.localizedDescription)", isError: true)
        }
    }

    // MARK: Port Forwards API

    private func loadTunnels() async {
        guard let endpoint = model.activeEndpoint else { return }
        loadingTunnels = true
        defer { loadingTunnels = false }

        do {
            let data = try await CommandCenterDaemonAPI.request(endpoint: endpoint, path: "/api/v2/tunnels")
            let decoded = try JSONDecoder().decode(CommandCenterTunnelsResponse.self, from: data)
            tunnels = decoded.tunnels ?? []
        } catch {
            showToast("加载端口转发失败：\(error.localizedDescription)", isError: true)
        }
    }

    private func createTunnel() async {
        guard let endpoint = model.activeEndpoint else { return }
        let trimmedListen = tunnelListenPort.trimmingCharacters(in: .whitespaces)
        let lp: Int
        if trimmedListen.isEmpty {
            lp = 0
        } else if let parsed = Int(trimmedListen), (1...65535).contains(parsed) {
            lp = parsed
        } else {
            showToast("监听端口需为 1–65535 的数字或留空自动分配", isError: true)
            return
        }
        guard let tp = Int(tunnelTargetPort.trimmingCharacters(in: .whitespaces)), (1...65535).contains(tp) else {
            showToast("请填写有效的目标端口 (1–65535)", isError: true)
            return
        }
        let host = tunnelTargetHost.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveHost = host.isEmpty ? "127.0.0.1" : host

        creatingTunnel = true
        defer { creatingTunnel = false }

        do {
            let data = try await CommandCenterDaemonAPI.request(
                endpoint: endpoint,
                path: "/api/v2/tunnels",
                method: "POST",
                jsonBody: [
                    "action": "create",
                    "listen_port": lp,
                    "target_host": effectiveHost,
                    "target_port": tp,
                ]
            )
            let decoded = try JSONDecoder().decode(CommandCenterTunnelsResponse.self, from: data)
            if let updated = decoded.tunnels {
                tunnels = updated
            } else {
                await loadTunnels()
            }
            tunnelListenPort = ""
            tunnelTargetPort = ""
            showToast("已创建端口转发 → \(effectiveHost):\(tp)")
        } catch {
            showToast("创建端口转发失败：\(error.localizedDescription)", isError: true)
        }
    }

    private func closeTunnel(_ tunnel: CommandCenterTunnel) async {
        guard let endpoint = model.activeEndpoint else { return }
        closingTunnelID = tunnel.id
        defer { closingTunnelID = nil }

        do {
            let data = try await CommandCenterDaemonAPI.request(
                endpoint: endpoint,
                path: "/api/v2/tunnels",
                method: "POST",
                jsonBody: ["action": "delete", "id": tunnel.id]
            )
            if let decoded = try? JSONDecoder().decode(CommandCenterTunnelsResponse.self, from: data),
               let updated = decoded.tunnels {
                tunnels = updated
            } else {
                tunnels.removeAll { $0.id == tunnel.id }
            }
            showToast("已关闭端口转发 :\(tunnel.listenPort)")
        } catch {
            // Fallback to RESTful DELETE if server supports `/api/v2/tunnels/:id`
            do {
                _ = try await CommandCenterDaemonAPI.request(
                    endpoint: endpoint,
                    path: "/api/v2/tunnels/\(tunnel.id)",
                    method: "DELETE"
                )
                tunnels.removeAll { $0.id == tunnel.id }
                showToast("已关闭端口转发 :\(tunnel.listenPort)")
            } catch {
                showToast("关闭端口转发失败：\(error.localizedDescription)", isError: true)
            }
        }
    }

    // MARK: Notifications API

    private func loadNotifyData() async {
        guard let endpoint = model.activeEndpoint else { return }
        loadingNotify = true
        defer { loadingNotify = false }

        do {
            let cfgData = try await CommandCenterDaemonAPI.request(endpoint: endpoint, path: "/api/v2/config")
            if let env = try? JSONDecoder().decode(CommandCenterConfigEnvelope.self, from: cfgData),
               let notif = env.config?.notifications {
                notifyConfig = notif
            }
            if let histData = try? await CommandCenterDaemonAPI.request(endpoint: endpoint, path: "/api/v2/notify/history"),
               let histEnv = try? JSONDecoder().decode(CommandCenterNotifyHistoryEnvelope.self, from: histData) {
                notifyHistory = histEnv.history ?? []
                if notifyConfig.channels.isEmpty, let histCfg = histEnv.config {
                    notifyConfig = histCfg
                }
            }
        } catch {
            showToast("加载通知规则失败：\(error.localizedDescription)", isError: true)
        }
    }

    private func addNotifyChannel() async {
        let trimmedURL = newChannelURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedURL.isEmpty else { return }
        let trimmedTok = newChannelToken.trimmingCharacters(in: .whitespacesAndNewlines)
        let ch = CommandCenterNotifyChannel(
            type: newChannelType,
            url: trimmedURL,
            enabled: true,
            token: trimmedTok.isEmpty ? nil : trimmedTok
        )
        notifyConfig.channels.append(ch)
        notifyConfig.enabled = true
        newChannelURL = ""
        newChannelToken = ""
        await saveNotifyConfig()
    }

    private func saveNotifyConfig() async {
        guard let endpoint = model.activeEndpoint else { return }
        savingNotify = true
        defer { savingNotify = false }

        let channelsPayload: [[String: Any]] = notifyConfig.channels.map { ch in
            var dict: [String: Any] = [
                "id": ch.id,
                "type": ch.type,
                "url": ch.url,
                "enabled": ch.enabled,
            ]
            if let tok = ch.token, !tok.isEmpty {
                dict["token"] = tok
            }
            return dict
        }

        let payload: [String: Any] = [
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

        do {
            _ = try await CommandCenterDaemonAPI.request(
                endpoint: endpoint,
                path: "/api/v2/config",
                method: "POST",
                jsonBody: payload
            )
            showToast("通知规则已保存")
        } catch {
            showToast("保存通知规则失败：\(error.localizedDescription)", isError: true)
        }
    }

    private func sendTestNotification() async {
        guard let endpoint = model.activeEndpoint else { return }
        testingNotify = true
        defer { testingNotify = false }

        do {
            _ = try await CommandCenterDaemonAPI.request(
                endpoint: endpoint,
                path: "/api/v2/notify/test",
                method: "POST",
                jsonBody: [
                    "title": "Kore 测试通知",
                    "body": "这是一条来自 Kore Apple 原生工作台的测试推送消息。",
                ]
            )
            showToast("测试通知已触发，请查收推送渠道")
            await loadNotifyData()
        } catch {
            showToast("发送测试通知失败：\(error.localizedDescription)", isError: true)
        }
    }
}

/// Calm, non-glass content card surface keeping typography, forms, and telemetry tables
/// crisp while reserving Apple Liquid Glass strictly for navigation & floating controls.
private struct CommandCenterCardSurface: ViewModifier {
    let cornerRadius: CGFloat
    let scheme: ColorScheme
    var accentBorder: Color? = nil

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        let fill = scheme == .dark ? Color(koreHex: 0x16171C) : Color(koreHex: 0xFFFFFF)
        let stroke = accentBorder ?? (scheme == .dark ? Color.white.opacity(0.085) : Color.black.opacity(0.08))
        content
            .background(fill, in: shape)
            .overlay(shape.strokeBorder(stroke, lineWidth: accentBorder != nil ? 1.15 : 0.75))
            .shadow(color: .black.opacity(scheme == .dark ? 0.20 : 0.045), radius: 8, y: 2)
    }
}
