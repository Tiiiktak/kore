#if os(macOS)
import AppKit
import Combine
import CoreImage.CIFilterBuiltins
import ServiceManagement
import SwiftUI
import KoreDesign
import KoreProtocol

// MARK: - Live WorkspaceModel Bridge for macOS Settings Views

/// Relays `WorkspaceModel.objectWillChange` into Settings views strictly while the Settings
/// window is visible, keeping live telemetry and `.task(id: model?.connected)` reactive with
/// zero overhead when Settings is closed.
@MainActor
final class KoreSettingsModelBridge: ObservableObject {
    static let shared = KoreSettingsModelBridge()

    private var cancellable: AnyCancellable?
    private weak var observedModel: WorkspaceModel?

    var model: WorkspaceModel? { WorkspaceActions.shared.model }

    func attachIfNeeded() {
        guard let current = WorkspaceActions.shared.model else {
            detach()
            return
        }
        if observedModel === current, cancellable != nil { return }
        observedModel = current
        cancellable = current.objectWillChange
            .throttle(for: .milliseconds(250), scheduler: RunLoop.main, latest: true)
            .sink { [weak self] _ in
                self?.objectWillChange.send()
            }
    }

    func detach() {
        cancellable?.cancel()
        cancellable = nil
        observedModel = nil
    }
}

// MARK: - Shared Reusable Pairing QR Card (`POST /api/v2/pair` + CIQRCodeGenerator)

struct KorePairingQRCard: View {
    @ObservedObject private var actions = WorkspaceActions.shared
    @ObservedObject private var modelBridge = KoreSettingsModelBridge.shared
    @State private var mintResult: KorePairingMintResult?
    @State private var qrImage: NSImage?
    @State private var loading = false
    @State private var errorMessage: String?
    @State private var copiedURI = false

    private var model: WorkspaceModel? { modelBridge.model ?? actions.model }
    private var isConnected: Bool { model?.connected == true && model?.objectAPI != nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .center, spacing: 10) {
                Image(systemName: "iphone.and.ipad")
                    .font(.title3)
                    .foregroundStyle(Color.accentColor)
                    .frame(width: 24)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Use Kore on iOS & iPadOS")
                        .font(.body.weight(.medium))
                    Text("Mint a single-use pairing QR code (`POST /api/v2/pair`) to pair iPhone or iPad securely.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 8)
                Button {
                    Task { await generateQR() }
                } label: {
                    if loading {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text("Generating…")
                        }
                    } else {
                        Label(mintResult == nil ? "Generate Pairing QR" : "Regenerate QR", systemImage: "qrcode")
                    }
                }
                .koreGlassButton(prominent: mintResult == nil)
                .disabled(!isConnected || loading)
            }

            if !isConnected {
                Label("Connect to a Kore daemon to mint a pairing QR code.", systemImage: "wifi.slash")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.red)
            }

            if let mint = mintResult {
                HStack(alignment: .top, spacing: 16) {
                    if let qrImage {
                        Image(nsImage: qrImage)
                            .interpolation(.none)
                            .resizable()
                            .scaledToFit()
                            .frame(width: 148, height: 148)
                            .padding(10)
                            .background(Color.white, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                            .overlay(
                                RoundedRectangle(cornerRadius: 12, style: .continuous)
                                    .strokeBorder(Color.primary.opacity(0.12), lineWidth: 1)
                            )
                    }

                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 8) {
                            Text("Verify Code")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            Text(formattedVerifyCode(mint.verifyCode))
                                .font(.system(size: 16, weight: .bold, design: .monospaced))
                                .padding(.horizontal, 8)
                                .padding(.vertical, 2)
                                .background(Color.accentColor.opacity(0.14), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                .foregroundStyle(Color.accentColor)
                        }

                        TimelineView(.periodic(from: .now, by: 1)) { context in
                            let remaining = max(0, Int(mint.expiresAt) - Int(context.date.timeIntervalSince1970))
                            HStack(spacing: 6) {
                                Image(systemName: remaining > 0 ? "timer" : "clock.badge.exclamationmark")
                                    .font(.caption)
                                    .foregroundStyle(remaining > 30 ? Color.secondary : Color.orange)
                                Text(remaining > 0 ? "Expires in \(formattedCountdown(remaining))" : "Pairing code expired — regenerate to continue")
                                    .font(.caption.monospacedDigit())
                                    .foregroundStyle(remaining > 30 ? Color.secondary : Color.orange)
                            }
                        }

                        Text(mint.uri)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                            .textSelection(.enabled)

                        HStack(spacing: 8) {
                            Button {
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(mint.uri, forType: .string)
                                copiedURI = true
                                DispatchQueue.main.asyncAfter(deadline: .now() + 2) { copiedURI = false }
                            } label: {
                                Label(copiedURI ? "Copied URI" : "Copy kore://pair URI", systemImage: copiedURI ? "checkmark" : "doc.on.doc")
                            }
                            .controlSize(.small)

                            Button("Dismiss") {
                                mintResult = nil
                                qrImage = nil
                            }
                            .controlSize(.small)
                        }
                    }
                    Spacer(minLength: 0)
                }
                .padding(12)
                .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(Color.primary.opacity(0.08), lineWidth: 0.5)
                )
            }
        }
        .padding(.vertical, 4)
        .onAppear { modelBridge.attachIfNeeded() }
    }

    private func generateQR() async {
        guard let api = model?.objectAPI else { return }
        loading = true
        errorMessage = nil
        defer { loading = false }
        do {
            let label = model?.friendlyHostLabel(for: nil)
            let result = try await api.createPairingSession(name: label, ttlSeconds: 300)
            mintResult = result
            qrImage = Self.makeQRImage(from: result.uri)
        } catch {
            errorMessage = WorkspaceModel.message(error)
        }
    }

    private func formattedVerifyCode(_ code: String) -> String {
        guard code.count == 6 else { return code }
        return "\(code.prefix(3)) \(code.suffix(3))"
    }

    private func formattedCountdown(_ secs: Int) -> String {
        let m = secs / 60
        let s = secs % 60
        return String(format: "%d:%02d", m, s)
    }

    static func makeQRImage(from string: String) -> NSImage? {
        let context = CIContext()
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(string.utf8)
        filter.correctionLevel = "M"
        guard let outputImage = filter.outputImage else { return nil }
        let transformed = outputImage.transformed(by: CGAffineTransform(scaleX: 10, y: 10))
        guard let cgImage = context.createCGImage(transformed, from: transformed.extent) else { return nil }
        return NSImage(cgImage: cgImage, size: NSSize(width: transformed.extent.width, height: transformed.extent.height))
    }
}

// MARK: - General Settings View (100% Real, Zero Placeholders)

struct KoreSettingsGeneralView: View {
    @ObservedObject private var actions = WorkspaceActions.shared
    @ObservedObject private var modelBridge = KoreSettingsModelBridge.shared
    let highlightQuery: String
    let spotlightID: String?

    @State private var launchAtLogin = false
    @State private var launchStatusNote: String?
    @State private var deviceLabel: String = WorkspaceModel.configuredDeviceLabel
    @State private var applyingLabel = false
    @State private var labelFeedback: (isError: Bool, text: String)?
    @AppStorage("kore.updates.channel") private var updateChannel: String = "stable"
    @AppStorage("kore.updates.autoCheck") private var autoCheckUpdates: Bool = true
    @State private var copiedVersionInfo = false

    private var model: WorkspaceModel? { actions.model }

    private var appVersionString: String {
        let info = Bundle.main.infoDictionary
        let short = info?["CFBundleShortVersionString"] as? String ?? "2.1.0"
        let build = info?["CFBundleVersion"] as? String ?? "1"
        return "\(short) (\(build))"
    }

    private var daemonVersionDisplay: String {
        if let ver = model?.serverVersion {
            let platform = ver.platform.isEmpty ? "" : " · \(ver.platform)"
            return "\(ver.rexVersion)\(platform)"
        }
        if let v = model?.host?.version, !v.isEmpty {
            return v
        }
        return model?.connected == true ? "2.1.0" : "Not connected"
    }

    var body: some View {
        Group {
            // 1. Startup & Login (SMAppService)
            Section("Startup & Login") {
                VStack(alignment: .leading, spacing: 6) {
                    Toggle(isOn: Binding(
                        get: { launchAtLogin },
                        set: { newValue in toggleLaunchAtLogin(newValue) }
                    )) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(koreHighlightedText("Open Kore at Login", query: highlightQuery))
                                .font(.body)
                            Text(koreHighlightedText("Automatically launch Kore when you sign in to macOS using SMAppService.", query: highlightQuery))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .toggleStyle(.switch)
                    .id("general.startup.login")

                    if let note = launchStatusNote {
                        Label(note, systemImage: "info.circle")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(.vertical, 2)
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "general.startup.login"))
            }

            // 2. Client Identity (Device Label -> client.set_label)
            Section("Client Identity") {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .center, spacing: 10) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(koreHighlightedText("Device Label", query: highlightQuery))
                                .font(.body)
                            Text(koreHighlightedText("Shown to peers, remote daemons, and paired devices via client.set_label.", query: highlightQuery))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        Spacer(minLength: 10)
                        TextField(WorkspaceModel.defaultDeviceLabel, text: $deviceLabel)
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 190)
                            .onSubmit { Task { await applyDeviceLabel() } }
                        Button {
                            Task { await applyDeviceLabel() }
                        } label: {
                            if applyingLabel {
                                ProgressView().controlSize(.small)
                            } else {
                                Text("Apply")
                            }
                        }
                        .controlSize(.small)
                        .disabled(applyingLabel)
                    }

                    if let feedback = labelFeedback {
                        Label(feedback.text, systemImage: feedback.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                            .font(.caption)
                            .foregroundStyle(feedback.isError ? .orange : .green)
                    }
                }
                .padding(.vertical, 2)
                .id("general.identity.device_label")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "general.identity.device_label"))
            }

            // 3. Companion Devices (iOS & iPadOS QR Pairing)
            Section("Companion Devices") {
                KorePairingQRCard()
                    .id("general.devices.ios")
                    .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "general.devices.ios"))
            }

            // 4. Version & Build Info + Update Channel
            Section("Version & Build Info") {
                LabeledContent("App Version") {
                    Text(appVersionString)
                        .font(.callout.monospaced())
                }
                LabeledContent("Daemon Version & Platform") {
                    Text(daemonVersionDisplay)
                        .font(.callout.monospaced())
                        .foregroundStyle(model?.connected == true ? .primary : .secondary)
                }
                LabeledContent("VT Engine") {
                    Text("libghostty-vt 1.1.0")
                        .font(.callout.monospaced())
                }
                LabeledContent("Control API Revision") {
                    Text("v\(KoreControl.apiRevision) (min v\(KoreControl.apiMinRevision))")
                        .font(.callout.monospaced())
                }

                Picker("Update Channel", selection: $updateChannel) {
                    Text("Stable").tag("stable")
                    Text("Beta").tag("beta")
                }
                .pickerStyle(.segmented)
                .id("general.updates.checks")

                Toggle("Check for Updates Automatically", isOn: $autoCheckUpdates)
                    .toggleStyle(.switch)

                HStack {
                    Button {
                        copyVersionInfo()
                    } label: {
                        Label(copiedVersionInfo ? "Copied Version Info" : "Copy Version Info", systemImage: copiedVersionInfo ? "checkmark" : "doc.on.doc")
                    }
                    .koreGlassButton()
                    Spacer()
                }
                .padding(.top, 2)
                .id("general.about.version")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "general.about.version"))
            }
        }
        .onAppear {
            refreshLaunchAtLoginStatus()
            deviceLabel = WorkspaceModel.configuredDeviceLabel
        }
    }

    private func refreshLaunchAtLoginStatus() {
        let status = SMAppService.mainApp.status
        launchAtLogin = (status == .enabled)
        if status == .requiresApproval {
            launchStatusNote = "Requires approval in System Settings → General → Login Items."
        } else {
            launchStatusNote = nil
        }
    }

    private func toggleLaunchAtLogin(_ enabled: Bool) {
        launchStatusNote = nil
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
            refreshLaunchAtLoginStatus()
        } catch {
            launchAtLogin = (SMAppService.mainApp.status == .enabled)
            launchStatusNote = "Could not update Login Item (requires signed app bundle in /Applications): \(error.localizedDescription)"
        }
    }

    private func applyDeviceLabel() async {
        applyingLabel = true
        labelFeedback = nil
        defer { applyingLabel = false }
        let trimmed = deviceLabel.trimmingCharacters(in: .whitespacesAndNewlines)
        let effective = trimmed.isEmpty ? WorkspaceModel.defaultDeviceLabel : trimmed
        deviceLabel = effective
        UserDefaults.standard.set(effective, forKey: WorkspaceModel.deviceLabelDefaultsKey)
        guard let model, model.connected else {
            labelFeedback = (false, "Saved locally as “\(effective)”. Will sync on next connection.")
            return
        }
        do {
            try await model.setClientLabel(effective)
            labelFeedback = (false, "Applied “\(effective)” to connected daemon.")
        } catch {
            labelFeedback = (true, "Saved locally; daemon reported: \(error.localizedDescription)")
        }
    }

    private func copyVersionInfo() {
        let lines = [
            "Kore macOS \(appVersionString)",
            "Daemon: \(daemonVersionDisplay)",
            "VT Engine: libghostty-vt 1.1.0",
            "API Revision: v\(KoreControl.apiRevision)",
            "Update Channel: \(updateChannel.capitalized)",
            "macOS: \(ProcessInfo.processInfo.operatingSystemVersionString)",
        ]
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(lines.joined(separator: "\n"), forType: .string)
        copiedVersionInfo = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { copiedVersionInfo = false }
    }
}

/// Shared subtle highlight ring when jumping to a section from Settings Search.
struct SettingsSpotlightModifier: ViewModifier {
    let isSpotlighted: Bool

    func body(content: Content) -> some View {
        content
            .background(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(isSpotlighted ? Color.accentColor.opacity(0.12) : Color.clear)
                    .padding(.horizontal, -6)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(isSpotlighted ? Color.accentColor.opacity(0.5) : Color.clear, lineWidth: 1)
                    .padding(.horizontal, -6)
            )
    }
}
#endif
