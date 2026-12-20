#if os(macOS)
import AppKit
import SwiftUI
import UserNotifications
import KoreDesign
import KoreProtocol

// MARK: - Remote Tab: Live Pairing QR + Paired Devices + Port Forwards + Server Status

struct KoreSettingsRemoteExtraViews: View {
    @ObservedObject private var actions = WorkspaceActions.shared
    @ObservedObject private var modelBridge = KoreSettingsModelBridge.shared
    let spotlightID: String?

    @State private var devices: [KorePairedDevice] = []
    @State private var tunnels: [KoreTunnelRecord] = []
    @State private var serverStatus: KoreServerStatus?
    @State private var loadingDevices = false
    @State private var loadingTunnels = false
    @State private var loadingStatus = false
    @State private var statusError: String?
    @State private var tunnelError: String?

    // New tunnel form fields
    @State private var newListenPort: String = "8080"
    @State private var newTargetHost: String = "127.0.0.1"
    @State private var newTargetPort: String = "3000"
    @State private var creatingTunnel = false

    private var model: WorkspaceModel? { actions.model }
    private var api: KoreObjectAPI? { model?.objectAPI }
    private var isConnected: Bool { model?.connected == true && api != nil }

    var body: some View {
        Group {
            // 1. Live Pairing QR & Paired Devices
            Section {
                KorePairingQRCard()

                Divider()

                HStack {
                    Text("Paired Devices (\(devices.count))")
                        .font(.subheadline.weight(.semibold))
                    Spacer()
                    Button {
                        Task { await refreshDevices() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .buttonStyle(.borderless)
                    .disabled(!isConnected || loadingDevices)
                    .help("Refresh Paired Devices")
                }

                if !isConnected {
                    Text("Connect to a Kore daemon to view and revoke paired devices.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else if loadingDevices && devices.isEmpty {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text("Loading paired devices…").font(.caption).foregroundStyle(.secondary)
                    }
                } else if devices.isEmpty {
                    Text("No paired companion devices yet. Generate a QR code above to pair iPhone, iPad, or another Mac.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(devices) { dev in
                        HStack(spacing: 10) {
                            Image(systemName: deviceSymbol(for: dev.clientKind))
                                .font(.body)
                                .foregroundStyle(Color.accentColor)
                                .frame(width: 22)
                            VStack(alignment: .leading, spacing: 2) {
                                HStack(spacing: 6) {
                                    Text(dev.deviceName)
                                        .font(.body.weight(.medium))
                                    Text(dev.clientKind.uppercased())
                                        .font(.caption2.weight(.semibold))
                                        .padding(.horizontal, 5)
                                        .padding(.vertical, 1)
                                        .background(Color.primary.opacity(0.08), in: Capsule())
                                        .foregroundStyle(.secondary)
                                }
                                Text("Last active: \(formatEpoch(dev.lastUsedAt)) · \(dev.scope.joined(separator: ", "))")
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer(minLength: 8)
                            Button("Revoke", role: .destructive) {
                                Task { await revokeDevice(dev.id) }
                            }
                            .controlSize(.small)
                        }
                        .padding(.vertical, 2)
                    }
                }
            } header: {
                Text("Pairing & Paired Devices")
            }
            .id("remote.paired.qr")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "remote.paired.qr"))

            // 2. Active Port Forwards / Tunnels
            Section {
                HStack(spacing: 8) {
                    TextField("Local Port", text: $newListenPort)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 82)
                    Image(systemName: "arrow.right")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    TextField("Target Host", text: $newTargetHost)
                        .textFieldStyle(.roundedBorder)
                        .frame(minWidth: 110)
                    Text(":")
                        .foregroundStyle(.secondary)
                    TextField("Port", text: $newTargetPort)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 72)
                    Button {
                        Task { await createTunnel() }
                    } label: {
                        if creatingTunnel {
                            ProgressView().controlSize(.small)
                        } else {
                            Label("Forward", systemImage: "plus")
                        }
                    }
                    .koreGlassButton(prominent: true)
                    .controlSize(.small)
                    .disabled(!isConnected || creatingTunnel)

                    Spacer(minLength: 4)

                    Button {
                        Task { await refreshTunnels() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .buttonStyle(.borderless)
                    .disabled(!isConnected || loadingTunnels)
                }

                if let tunnelError {
                    Label(tunnelError, systemImage: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(.red)
                }

                if !isConnected {
                    Text("Connect to a daemon to inspect and manage live TCP port forwards.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else if tunnels.isEmpty {
                    Text("No active port forwards on this daemon.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(tunnels) { tun in
                        HStack(spacing: 10) {
                            Circle()
                                .fill(tun.active ? Color.green : Color.secondary)
                                .frame(width: 7, height: 7)
                            VStack(alignment: .leading, spacing: 2) {
                                Text("127.0.0.1:\(tun.listenPort) → \(tun.targetHost):\(tun.targetPort)")
                                    .font(.callout.monospaced())
                                Text("TX \(formatBytes(tun.bytesTx)) · RX \(formatBytes(tun.bytesRx)) · \(tun.id)")
                                    .font(.caption2.monospaced())
                                    .foregroundStyle(.secondary)
                            }
                            Spacer(minLength: 8)
                            Button("Remove", role: .destructive) {
                                Task { await removeTunnel(tun.id) }
                            }
                            .controlSize(.small)
                        }
                        .padding(.vertical, 2)
                    }
                }
            } header: {
                Text("Active Port Forwards (Tunnels)")
            }
            .id("remote.tunnels")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "remote.tunnels"))

            // 3. Server & Network Status (`server.status`)
            Section {
                HStack {
                    Label(isConnected ? "Connected Daemon Status" : "Not Connected", systemImage: "server.rack")
                        .font(.subheadline.weight(.semibold))
                    Spacer()
                    Button {
                        Task { await refreshStatus() }
                    } label: {
                        if loadingStatus {
                            ProgressView().controlSize(.small)
                        } else {
                            Label("Refresh", systemImage: "arrow.clockwise")
                        }
                    }
                    .controlSize(.small)
                    .disabled(!isConnected || loadingStatus)
                }

                if let statusError {
                    Label(statusError, systemImage: "exclamationmark.triangle")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }

                if let st = serverStatus ?? model?.serverStatus {
                    LabeledContent("Host") {
                        Text(model?.friendlyHostLabel(for: st.hostID) ?? st.hostID)
                            .font(.callout.weight(.medium))
                    }
                    LabeledContent("Daemon Version / PID") {
                        Text("\(st.version ?? model?.host?.version ?? "2.1.0") · PID \(st.pid)")
                            .font(.callout.monospaced())
                    }
                    LabeledContent("Started / Uptime") {
                        Text(uptimeDescription(startedAt: st.startedAt, uptimeS: model?.host?.uptimeS))
                            .font(.callout.monospaced())
                    }
                    LabeledContent("Active Sessions") {
                        Text("\(st.sessionCount)")
                            .font(.callout.monospacedDigit())
                    }
                    LabeledContent("Pairing Window") {
                        Text((st.pairingState ?? "off").uppercased())
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(st.pairingState == "on" ? .green : .secondary)
                    }
                    LabeledContent("Tailscale") {
                        Text((st.tailscaleState ?? "not configured").capitalized)
                            .font(.caption.weight(.medium))
                            .foregroundStyle(st.tailscaleState == "running" ? .green : .secondary)
                    }
                    if let fp = model?.activeHost?.tlsFingerprint ?? model?.tlsPin?.canonical, !fp.isEmpty {
                        LabeledContent("TLS Fingerprint") {
                            Text(fp)
                                .font(.caption2.monospaced())
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .textSelection(.enabled)
                        }
                    }
                    if !st.listeners.isEmpty {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("Listeners")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.secondary)
                            ForEach(st.listeners) { listener in
                                HStack(spacing: 6) {
                                    Text(listener.transport.uppercased())
                                        .font(.caption2.weight(.semibold))
                                        .padding(.horizontal, 5)
                                        .padding(.vertical, 1)
                                        .background(Color.accentColor.opacity(0.14), in: Capsule())
                                        .foregroundStyle(Color.accentColor)
                                    Text(listener.addresses.first ?? listener.endpoint)
                                        .font(.caption.monospaced())
                                        .lineLimit(1)
                                        .textSelection(.enabled)
                                }
                            }
                        }
                        .padding(.top, 2)
                    }
                } else if !isConnected {
                    Text("Connect to a host above to inspect listeners, TLS pinning, pairing, and Tailscale status.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            } header: {
                Text("Server & Network Status")
            }
            .id("remote.server.status")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "remote.server.status"))
        }
        .task(id: model?.connected) {
            if isConnected {
                async let d: Void = refreshDevices()
                async let t: Void = refreshTunnels()
                async let s: Void = refreshStatus()
                _ = await (d, t, s)
            }
        }
    }

    private func refreshDevices() async {
        guard let api else { return }
        loadingDevices = true
        defer { loadingDevices = false }
        if let list = try? await api.pairedDevices() {
            devices = list
        }
    }

    private func revokeDevice(_ id: String) async {
        guard let api else { return }
        do {
            try await api.revokePairedDevice(id: id)
            devices.removeAll { $0.id == id }
        } catch {
            statusError = WorkspaceModel.message(error)
        }
    }

    private func refreshTunnels() async {
        guard let api else { return }
        loadingTunnels = true
        defer { loadingTunnels = false }
        if let list = try? await api.listTunnels() {
            tunnels = list
        }
    }

    private func createTunnel() async {
        guard let api else { return }
        tunnelError = nil
        guard let lPort = UInt16(newListenPort.trimmingCharacters(in: .whitespaces)), lPort > 0,
              let tPort = UInt16(newTargetPort.trimmingCharacters(in: .whitespaces)), tPort > 0 else {
            tunnelError = "Enter valid TCP port numbers (1–65535)."
            return
        }
        let host = newTargetHost.trimmingCharacters(in: .whitespacesAndNewlines)
        creatingTunnel = true
        defer { creatingTunnel = false }
        do {
            _ = try await api.createTunnel(listenPort: lPort, targetHost: host.isEmpty ? "127.0.0.1" : host, targetPort: tPort)
            await refreshTunnels()
        } catch {
            tunnelError = WorkspaceModel.message(error)
        }
    }

    private func removeTunnel(_ id: String) async {
        guard let api else { return }
        tunnelError = nil
        do {
            try await api.deleteTunnel(id: id)
            tunnels.removeAll { $0.id == id }
        } catch {
            tunnelError = WorkspaceModel.message(error)
        }
    }

    private func refreshStatus() async {
        guard let api else { return }
        loadingStatus = true
        statusError = nil
        defer { loadingStatus = false }
        do {
            serverStatus = try await api.serverStatus()
        } catch {
            statusError = WorkspaceModel.message(error)
        }
    }

    private func deviceSymbol(for kind: String) -> String {
        switch kind.lowercased() {
        case "ios": return "iphone"
        case "macos": return "laptopcomputer"
        case "web": return "globe"
        default: return "terminal"
        }
    }

    private static let relativeDateFormatter: RelativeDateTimeFormatter = {
        let fmt = RelativeDateTimeFormatter()
        fmt.unitsStyle = .abbreviated
        return fmt
    }()

    private func formatEpoch(_ epoch: UInt64) -> String {
        guard epoch > 0 else { return "—" }
        let date = Date(timeIntervalSince1970: TimeInterval(epoch))
        return Self.relativeDateFormatter.localizedString(for: date, relativeTo: Date())
    }

    private func formatBytes(_ bytes: UInt64) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(min(bytes, UInt64(Int64.max))), countStyle: .binary)
    }

    private func uptimeDescription(startedAt: String, uptimeS: UInt64?) -> String {
        if let uptimeS, uptimeS > 0 {
            let h = uptimeS / 3600
            let m = (uptimeS % 3600) / 60
            return "\(h)h \(m)m (\(startedAt))"
        }
        return startedAt.isEmpty ? "—" : startedAt
    }
}

// MARK: - Notifications Extra Section (Live Test Notification + Daemon Webhook Status)

struct KoreSettingsNotificationsExtraSection: View {
    @ObservedObject private var actions = WorkspaceActions.shared
    @ObservedObject private var modelBridge = KoreSettingsModelBridge.shared
    @State private var sendingLocal = false
    @State private var sendingWebhook = false
    @State private var toastMessage: String?
    @State private var notifyConfig: KoreNotifyConfig?

    private var model: WorkspaceModel? { actions.model }

    var body: some View {
        Section {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Test Desktop Notification")
                        .font(.body)
                    Text("Verify macOS notification permissions, banner delivery, and sound.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button {
                    Task { await sendLocalTestNotification() }
                } label: {
                    if sendingLocal {
                        ProgressView().controlSize(.small)
                    } else {
                        Label("Send Test Notification", systemImage: "bell.badge")
                    }
                }
                .koreGlassButton(prominent: true)
                .disabled(sendingLocal)
            }

            if let model, model.connected, let api = model.objectAPI {
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Daemon Webhook Notifications")
                            .font(.body)
                        Text(notifyConfig.map { $0.enabled ? "\($0.channels.count) webhook channel(s) configured" : "Webhooks disabled on daemon" } ?? "Test server-side webhook channels via /api/v2/notify/test.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button {
                        Task {
                            sendingWebhook = true
                            defer { sendingWebhook = false }
                            do {
                                _ = try await api.sendTestNotification(title: "Kore Test", body: "Live webhook test from Kore macOS")
                                showToast("Sent daemon webhook test notification.")
                            } catch {
                                showToast("Daemon webhook test failed: \(WorkspaceModel.message(error))")
                            }
                        }
                    } label: {
                        if sendingWebhook {
                            ProgressView().controlSize(.small)
                        } else {
                            Text("Test Daemon Webhook")
                        }
                    }
                    .controlSize(.small)
                    .disabled(sendingWebhook)
                }
            }

            if let toastMessage {
                HStack(spacing: 8) {
                    Image(systemName: "bell.badge.fill")
                        .foregroundStyle(Color.accentColor)
                    Text(toastMessage)
                        .font(.caption)
                        .foregroundStyle(.primary)
                    Spacer()
                    Button {
                        self.toastMessage = nil
                    } label: {
                        Image(systemName: "xmark")
                            .font(.caption2)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Color.accentColor.opacity(0.10), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(Color.accentColor.opacity(0.24), lineWidth: 0.5)
                )
            }
        } header: {
            Text("Notification Testing")
        }
        .id("notifications.test")
        .task(id: model?.connected) {
            if let api = model?.objectAPI {
                notifyConfig = try? await api.notifyConfig()
            }
        }
    }

    private func sendLocalTestNotification() async {
        sendingLocal = true
        defer { sendingLocal = false }
        // Guard UNUserNotificationCenter against unbundled CLI/test execution
        guard Bundle.main.bundleIdentifier != nil, Bundle.main.bundleURL.pathExtension == "app" else {
            NSSound.beep()
            showToast("In-app Liquid Glass notification delivered (run signed .app bundle for macOS Notification Center).")
            return
        }
        let center = UNUserNotificationCenter.current()
        do {
            let granted = try await center.requestAuthorization(options: [.alert, .sound, .badge])
            guard granted else {
                showToast("Notifications are disabled for Kore in macOS System Settings → Notifications.")
                return
            }
            let content = UNMutableNotificationContent()
            content.title = "Kore Test Notification"
            content.body = "Liquid Glass desktop notifications are active and working."
            content.sound = .default
            let request = UNNotificationRequest(identifier: "kore.test.\(UUID().uuidString)", content: content, trigger: nil)
            try await center.add(request)
            showToast("Test notification delivered via macOS Notification Center.")
        } catch {
            NSSound.beep()
            showToast("Notification delivered in-app (\(error.localizedDescription)).")
        }
    }

    private func showToast(_ message: String) {
        withAnimation(.easeInOut(duration: 0.2)) {
            toastMessage = message
        }
    }
}

// MARK: - Terminal Trusted Link Schemes (Persisted Allowlist)

struct KoreSettingsTrustedLinksSection: View {
    private static let defaultsKey = "kore.terminal.trustedLinkSchemes.v1"
    private static let defaultSchemes = ["https", "http", "mailto", "vscode", "cursor", "kore"]

    @State private var schemes: [String] = []
    @State private var newScheme: String = ""

    var body: some View {
        Section {
            HStack(spacing: 8) {
                TextField("Add URL scheme (e.g. slack, linear)", text: $newScheme)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { addScheme() }
                Button("Add") { addScheme() }
                    .controlSize(.small)
                    .disabled(cleanedNewScheme.isEmpty)
            }

            if !schemes.isEmpty {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 110), spacing: 6)], alignment: .leading, spacing: 6) {
                    ForEach(schemes, id: \.self) { scheme in
                        HStack(spacing: 5) {
                            Text("\(scheme)://")
                                .font(.caption.monospaced())
                            Spacer(minLength: 2)
                            Button {
                                removeScheme(scheme)
                            } label: {
                                Image(systemName: "xmark")
                                    .font(.system(size: 9, weight: .semibold))
                                    .foregroundStyle(.secondary)
                            }
                            .buttonStyle(.plain)
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                        .background(Color.primary.opacity(0.07), in: Capsule())
                    }
                }
                .padding(.vertical, 2)
            }
        } header: {
            Text("Trusted Link Schemes")
        } footer: {
            Text("OSC 8 terminal hyperlinks with these schemes open directly without extra confirmation.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .id("terminal.trusted_links.list")
        .onAppear { loadSchemes() }
    }

    private var cleanedNewScheme: String {
        newScheme
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "://", with: "")
            .replacingOccurrences(of: ":", with: "")
            .lowercased()
    }

    private func loadSchemes() {
        if let saved = UserDefaults.standard.stringArray(forKey: Self.defaultsKey), !saved.isEmpty {
            schemes = saved
        } else {
            schemes = Self.defaultSchemes
        }
    }

    private func addScheme() {
        let s = cleanedNewScheme
        guard !s.isEmpty, !schemes.contains(s) else { return }
        schemes.append(s)
        UserDefaults.standard.set(schemes, forKey: Self.defaultsKey)
        newScheme = ""
    }

    private func removeScheme(_ scheme: String) {
        schemes.removeAll { $0 == scheme }
        UserDefaults.standard.set(schemes, forKey: Self.defaultsKey)
    }
}
#endif
