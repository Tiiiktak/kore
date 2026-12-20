#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

// MARK: - Developer Diagnostics & Live Telemetry View (100% Real & Bilingual)

struct KoreSettingsDeveloperView: View {
    @ObservedObject var store: KoreSettingsStore
    @ObservedObject private var actions = WorkspaceActions.shared
    @ObservedObject private var modelBridge = KoreSettingsModelBridge.shared
    @ObservedObject private var lang = SettingsLanguageStore.shared
    let highlightQuery: String
    let spotlightID: String?

    @State private var copiedReport = false
    @State private var resetting = false
    @State private var actionFeedback: String?

    private var model: WorkspaceModel? { modelBridge.model ?? actions.model }

    private var koreConfigPath: String {
        if let xdg = ProcessInfo.processInfo.environment["XDG_CONFIG_HOME"], !xdg.isEmpty {
            return (xdg as NSString).appendingPathComponent("kore/kore.toml")
        }
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        return "\(home)/.config/kore/kore.toml"
    }

    private var wsStateDescription: String {
        guard let model else { return SettingsL10n.tr("settings.developer.ws.unavailable") }
        switch model.terminalState {
        case .idle: return SettingsL10n.tr("settings.developer.ws.idle")
        case .connecting: return SettingsL10n.tr("settings.developer.ws.connecting")
        case .open: return SettingsL10n.tr("settings.developer.ws.open")
        case .reconnecting: return SettingsL10n.tr("settings.developer.ws.reconnecting")
        case .failed(let msg): return SettingsL10n.tr("settings.developer.ws.failed", msg)
        }
    }

    private var activeTransportDescription: String {
        guard let model, model.connected else { return SettingsL10n.tr("settings.developer.transport.disconnected") }
        if model.relayHostID != nil { return SettingsL10n.tr("settings.developer.transport.relay") }
        if model.sshTunnel != nil { return SettingsL10n.tr("settings.developer.transport.ssh") }
        if model.unixBridge != nil { return SettingsL10n.tr("settings.developer.transport.unix") }
        if model.moshTransport != nil { return SettingsL10n.tr("settings.developer.transport.mosh") }
        let lower = model.address.lowercased()
        if lower.hasPrefix("https://") { return SettingsL10n.tr("settings.developer.transport.https") }
        if lower.hasPrefix("http://") { return SettingsL10n.tr("settings.developer.transport.http") }
        return SettingsL10n.tr("settings.developer.transport.direct")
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

    private var developerGroups: [KoreSettingGroupSection] {
        KoreSettingsSchema.groups(in: .developer)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            // 1. Live Telemetry
            VStack(alignment: .leading, spacing: 8) {
                SettingsSectionHeader(title: SettingsL10n.tr("settings.developer.telemetry.header"))
                SettingsGroupedCard {
                    telemetryRow(SettingsL10n.tr("settings.developer.telemetry.ws_state")) {
                        HStack(spacing: 6) {
                            Circle()
                                .fill(model?.terminalState == .open ? Color.green : (model?.connected == true ? Color.orange : Color.secondary))
                                .frame(width: 7, height: 7)
                            Text(wsStateDescription)
                                .font(.callout.monospaced())
                        }
                    }
                    SettingsCardDivider(verticalPadding: 8)
                    telemetryRow(SettingsL10n.tr("settings.developer.telemetry.rtt")) {
                        if let rtt = model?.terminalRTTms {
                            SettingsNumericText(text: "\(rtt) ms", value: Double(rtt), font: .callout.monospacedDigit())
                        } else {
                            Text("—").font(.callout.monospacedDigit()).foregroundStyle(.secondary)
                        }
                    }
                    SettingsCardDivider(verticalPadding: 8)
                    telemetryRow(SettingsL10n.tr("settings.developer.telemetry.last_seq")) {
                        let seq = model?.controlLastSeq ?? 0
                        SettingsNumericText(text: "\(seq)", value: Double(seq), font: .callout.monospacedDigit())
                    }
                    SettingsCardDivider(verticalPadding: 8)
                    telemetryRow(SettingsL10n.tr("settings.developer.telemetry.active_host")) {
                        Text("\(model?.friendlyHostLabel(for: nil) ?? SettingsL10n.tr("settings.general.about.not_connected")) · \(activeTransportDescription)")
                            .font(.callout)
                    }
                    SettingsCardDivider(verticalPadding: 8)
                    telemetryRow(SettingsL10n.tr("settings.developer.telemetry.endpoint")) {
                        Text(sanitizedAddress)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                    SettingsCardDivider(verticalPadding: 8)
                    telemetryRow(SettingsL10n.tr("settings.developer.telemetry.objects")) {
                        let sessions = model?.sessions.count ?? 0
                        let panes = model?.allPaneIDs.count ?? 0
                        SettingsNumericText(
                            text: SettingsL10n.tr("settings.developer.telemetry.objects_fmt", sessions, totalWindowCount, panes),
                            value: Double(sessions + totalWindowCount + panes),
                            font: .callout.monospacedDigit()
                        )
                    }
                    if let cid = model?.controlClientID {
                        SettingsCardDivider(verticalPadding: 8)
                        telemetryRow(SettingsL10n.tr("settings.developer.telemetry.client_id")) {
                            Text(cid)
                                .font(.caption2.monospaced())
                                .foregroundStyle(.secondary)
                                .textSelection(.enabled)
                        }
                    }
                    if let bootID = model?.controlBootID {
                        SettingsCardDivider(verticalPadding: 8)
                        telemetryRow(SettingsL10n.tr("settings.developer.telemetry.boot_id")) {
                            Text(bootID)
                                .font(.caption2.monospaced())
                                .foregroundStyle(.secondary)
                                .textSelection(.enabled)
                        }
                    }
                }
            }
            .id("developer.diagnostics.tools")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "developer.diagnostics.tools"))
            .settingsStaggeredCard(index: 0)

            // 2. Configuration & Debug Recovery
            VStack(alignment: .leading, spacing: 8) {
                SettingsSectionHeader(
                    title: SettingsL10n.tr("settings.developer.recovery.header"),
                    subtitle: SettingsL10n.tr("settings.developer.recovery.footer")
                )
                SettingsGroupedCard {
                    HStack(spacing: 10) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(koreHighlightedText(SettingsL10n.tr("settings.developer.recovery.config_file"), query: highlightQuery))
                                .font(.system(size: 13))
                            Text(koreConfigPath)
                                .font(.caption2.monospaced())
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .textSelection(.enabled)
                        }
                        Spacer(minLength: 8)
                        Button(SettingsL10n.tr("settings.developer.recovery.reveal_finder")) {
                            revealConfigInFinder()
                        }
                        .controlSize(.small)
                    }

                    SettingsCardDivider()

                    HStack(spacing: 10) {
                        Button {
                            copyFullDebugReport()
                        } label: {
                            Label(
                                copiedReport
                                    ? SettingsL10n.tr("settings.developer.recovery.copied_report")
                                    : SettingsL10n.tr("settings.developer.recovery.copy_report"),
                                systemImage: copiedReport ? "checkmark" : "doc.on.clipboard"
                            )
                        }
                        .koreGlassButton()

                        Button {
                            Task { await resetAndReconnect() }
                        } label: {
                            if resetting {
                                HStack(spacing: 6) {
                                    ProgressView().controlSize(.small)
                                    Text(SettingsL10n.tr("settings.developer.recovery.reconnecting"))
                                }
                            } else {
                                Label(SettingsL10n.tr("settings.developer.recovery.reset_reconnect"), systemImage: "arrow.triangle.2.circlepath")
                            }
                        }
                        .controlSize(.small)
                        .disabled(resetting || model == nil)

                        Spacer()
                    }

                    if let actionFeedback {
                        SettingsCardDivider(verticalPadding: 8)
                        Label(actionFeedback, systemImage: "checkmark.circle.fill")
                            .font(.caption)
                            .foregroundStyle(.green)
                    }
                }
            }
            .id("developer.config.actions")
            .settingsStaggeredCard(index: 1)

            // 3. Developer Schema Groups (Developer Mode & Experimental Features)
            ForEach(Array(developerGroups.enumerated()), id: \.element.id) { idx, group in
                VStack(alignment: .leading, spacing: 8) {
                    SettingsSectionHeader(title: SettingsL10n.groupTitle(tab: .developer, group: group.group))
                    SettingsGroupedCard {
                        ForEach(Array(group.settings.enumerated()), id: \.element.id) { rowIdx, descriptor in
                            if rowIdx > 0 {
                                SettingsCardDivider()
                            }
                            KoreSettingRowView(
                                descriptor: descriptor,
                                store: store,
                                highlightQuery: highlightQuery,
                                isSpotlighted: spotlightID == descriptor.key
                            )
                            .id(descriptor.key)
                        }
                    }
                }
                .settingsStaggeredCard(index: idx + 2)
            }
        }
        .id("developer-lang-\(lang.resolvedLanguageCode)")
    }

    private func telemetryRow<Trailing: View>(_ title: String, @ViewBuilder trailing: () -> Trailing) -> some View {
        HStack(spacing: 12) {
            Text(title)
                .font(.system(size: 13))
            Spacer(minLength: 8)
            trailing()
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
        actionFeedback = SettingsL10n.tr("settings.developer.recovery.reconnected")
    }
}
#endif
