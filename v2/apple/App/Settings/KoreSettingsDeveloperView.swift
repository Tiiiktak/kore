#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

// MARK: - Developer Diagnostics & Live Telemetry View (100% Real)

struct KoreSettingsDeveloperView: View {
    @ObservedObject private var actions = WorkspaceActions.shared
    @ObservedObject private var modelBridge = KoreSettingsModelBridge.shared
    let highlightQuery: String
    let spotlightID: String?

    @State private var copiedReport = false
    @State private var resetting = false
    @State private var actionFeedback: String?

    private var model: WorkspaceModel? { actions.model }

    private var koreConfigPath: String {
        if let xdg = ProcessInfo.processInfo.environment["XDG_CONFIG_HOME"], !xdg.isEmpty {
            return (xdg as NSString).appendingPathComponent("kore/kore.toml")
        }
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        return "\(home)/.config/kore/kore.toml"
    }

    private var wsStateDescription: String {
        guard let model else { return "Unavailable" }
        switch model.terminalState {
        case .idle: return "Idle"
        case .connecting: return "Connecting"
        case .open: return "Open (Live)"
        case .reconnecting: return "Reconnecting"
        case .failed(let msg): return "Failed (\(msg))"
        }
    }

    private var activeTransportDescription: String {
        guard let model, model.connected else { return "Disconnected" }
        if model.relayHostID != nil { return "Relay" }
        if model.sshTunnel != nil { return "SSH Tunnel" }
        if model.unixBridge != nil { return "Unix Socket" }
        if model.moshTransport != nil { return "Mosh" }
        let lower = model.address.lowercased()
        if lower.hasPrefix("https://") { return "HTTPS (Direct)" }
        if lower.hasPrefix("http://") { return "HTTP (Direct)" }
        return "Direct"
    }

    private var sanitizedAddress: String {
        guard let model, !model.address.isEmpty, let url = URL(string: model.address) else { return "—" }
        var comps = URLComponents(url: url, resolvingAgainstBaseURL: false)
        comps?.user = nil
        comps?.password = nil
        comps?.query = nil
        return comps?.string ?? model.address
    }

    private var totalWindowCount: Int {
        guard let model else { return 0 }
        return model.sessions.reduce(0) { $0 + model.windows(in: $1).count }
    }

    var body: some View {
        Group {
            // 1. Live Connection & Stream Telemetry
            Section {
                LabeledContent("WebSocket State") {
                    HStack(spacing: 6) {
                        Circle()
                            .fill(model?.terminalState == .open ? Color.green : (model?.connected == true ? Color.orange : Color.secondary))
                            .frame(width: 7, height: 7)
                        Text(wsStateDescription)
                            .font(.callout.monospaced())
                    }
                }
                LabeledContent("Round-Trip Latency (RTT)") {
                    Text(model?.terminalRTTms.map { "\($0) ms" } ?? "—")
                        .font(.callout.monospacedDigit())
                }
                LabeledContent("Control Event Seq (last_seq)") {
                    Text("\(model?.controlLastSeq ?? 0)")
                        .font(.callout.monospacedDigit())
                }
                LabeledContent("Active Host & Transport") {
                    Text("\(model?.friendlyHostLabel(for: nil) ?? "Not Connected") · \(activeTransportDescription)")
                        .font(.callout)
                }
                LabeledContent("Endpoint") {
                    Text(sanitizedAddress)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                LabeledContent("Workspace Objects") {
                    Text("\(model?.sessions.count ?? 0) sessions · \(totalWindowCount) windows · \(model?.allPaneIDs.count ?? 0) blocks")
                        .font(.callout.monospacedDigit())
                }
                if let cid = model?.controlClientID {
                    LabeledContent("Client ID") {
                        Text(cid)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                            .textSelection(.enabled)
                    }
                }
                if let bootID = model?.controlBootID {
                    LabeledContent("Daemon Boot ID") {
                        Text(bootID)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                            .textSelection(.enabled)
                    }
                }
            } header: {
                Text("Live Telemetry")
            }
            .id("developer.diagnostics.tools")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "developer.diagnostics.tools"))

            // 2. Configuration & Debug Actions
            Section {
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(koreHighlightedText("Configuration File (kore.toml)", query: highlightQuery))
                            .font(.body)
                        Text(koreConfigPath)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                    }
                    Spacer(minLength: 8)
                    Button("Reveal in Finder") {
                        revealConfigInFinder()
                    }
                    .controlSize(.small)
                }

                HStack(spacing: 10) {
                    Button {
                        copyFullDebugReport()
                    } label: {
                        Label(copiedReport ? "Copied Debug Report" : "Copy Full Debug Report", systemImage: copiedReport ? "checkmark" : "doc.on.clipboard")
                    }
                    .koreGlassButton()

                    Button {
                        Task { await resetAndReconnect() }
                    } label: {
                        if resetting {
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text("Reconnecting…")
                            }
                        } else {
                            Label("Reset Local Caches & Reconnect", systemImage: "arrow.triangle.2.circlepath")
                        }
                    }
                    .controlSize(.small)
                    .disabled(resetting || model == nil)

                    Spacer()
                }
                .padding(.top, 2)

                if let actionFeedback {
                    Label(actionFeedback, systemImage: "checkmark.circle.fill")
                        .font(.caption)
                        .foregroundStyle(.green)
                }
            } header: {
                Text("Diagnostics & Recovery")
            } footer: {
                Text("Debug reports exclude Bearer tokens and Keychain credentials.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .id("developer.config.actions")
        }
    }

    private func revealConfigInFinder() {
        let fm = FileManager.default
        let url = URL(fileURLWithPath: koreConfigPath)
        if fm.fileExists(atPath: koreConfigPath) {
            NSWorkspace.shared.activateFileViewerSelecting([url])
        } else {
            let parent = url.deletingLastPathComponent()
            try? fm.createDirectory(at: parent, withIntermediateDirectories: true)
            NSWorkspace.shared.open(parent)
        }
    }

    private func copyFullDebugReport() {
        let info = Bundle.main.infoDictionary
        let short = info?["CFBundleShortVersionString"] as? String ?? "2.1.0"
        let build = info?["CFBundleVersion"] as? String ?? "1"
        let lines = [
            "=== Kore Diagnostics Report ===",
            "Timestamp: \(ISO8601DateFormatter().string(from: Date()))",
            "App: Kore macOS \(short) (\(build))",
            "macOS: \(ProcessInfo.processInfo.operatingSystemVersionString)",
            "VT Engine: libghostty-vt 1.1.0 (enabled=\(KoreTerminalStreamController.usesEngine))",
            "API Revision: v\(KoreControl.apiRevision)",
            "Connected: \(model?.connected == true)",
            "Active Host: \(model?.friendlyHostLabel(for: nil) ?? "none")",
            "Transport: \(activeTransportDescription)",
            "Endpoint: \(sanitizedAddress)",
            "WS State: \(wsStateDescription)",
            "RTT: \(model?.terminalRTTms.map { "\($0) ms" } ?? "n/a")",
            "last_seq: \(model?.controlLastSeq ?? 0)",
            "Client ID: \(model?.controlClientID ?? "n/a")",
            "Boot ID: \(model?.controlBootID ?? "n/a")",
            "Daemon Version: \(model?.serverVersion?.rexVersion ?? model?.host?.version ?? "n/a")",
            "Sessions: \(model?.sessions.count ?? 0), Windows: \(totalWindowCount), Blocks: \(model?.allPaneIDs.count ?? 0)",
            "Saved Hosts: \(model?.hosts.count ?? 0)",
            "Config Path: \(koreConfigPath)",
        ]
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(lines.joined(separator: "\n"), forType: .string)
        copiedReport = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { copiedReport = false }
    }

    private func resetAndReconnect() async {
        guard let model else { return }
        resetting = true
        actionFeedback = nil
        defer { resetting = false }
        await model.clearLocalCachesAndReconnect()
        actionFeedback = "Local caches cleared and stream reconnected."
    }
}
#endif
