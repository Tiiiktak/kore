#if os(macOS)
import AppKit
import ApplicationServices
import AVFoundation
import CoreGraphics
import SwiftUI
import KoreDesign

// MARK: - Integrations & Permissions View (100% Real Live Checks & Bilingual i18n)

struct KoreSettingsIntegrationsView: View {
    @ObservedObject private var lang = SettingsLanguageStore.shared
    let highlightQuery: String
    let spotlightID: String?

    struct IntegrationCheck: Identifiable {
        let id: String
        let titleKey: String
        let detail: String
        let path: String
        let installed: Bool
    }

    struct PrivacyCheck: Identifiable {
        let id: String
        let titleKey: String
        let detailKey: String
        let statusKey: String
        let granted: Bool
        let systemSettingsURL: String
    }

    @State private var agentChecks: [IntegrationCheck] = []
    @State private var koreBinaryPath: String?
    @State private var acpAvailable = false
    @State private var privacyChecks: [PrivacyCheck] = []
    @State private var runningSetup = false
    @State private var setupOutput: String?
    @State private var setupFailed = false

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            // 1. Coding Agents (Universal Skill, Hooks & ACP)
            VStack(alignment: .leading, spacing: 8) {
                SettingsSectionHeader(
                    title: SettingsL10n.tr("settings.integrations.agents.header"),
                    subtitle: SettingsL10n.tr("settings.integrations.agents.footer")
                )
                SettingsGroupedCard {
                    HStack(spacing: 8) {
                        Button {
                            Task { await runSkillSetup() }
                        } label: {
                            if runningSetup {
                                HStack(spacing: 6) {
                                    ProgressView().controlSize(.small)
                                    Text(SettingsL10n.tr("settings.integrations.agents.running_setup"))
                                }
                            } else {
                                Label(SettingsL10n.tr("settings.integrations.agents.setup_all"), systemImage: "wand.and.stars")
                            }
                        }
                        .koreGlassButton(prominent: true)
                        .disabled(runningSetup || koreBinaryPath == nil)

                        Spacer()

                        Button {
                            refreshAll()
                        } label: {
                            Label(SettingsL10n.tr("settings.integrations.agents.refresh"), systemImage: "arrow.clockwise")
                        }
                        .controlSize(.small)
                    }

                    SettingsCardDivider()

                    if koreBinaryPath == nil {
                        Label(SettingsL10n.tr("settings.integrations.agents.cli_missing"), systemImage: "exclamationmark.triangle")
                            .font(.system(size: 12))
                            .foregroundStyle(.orange)
                    } else if let bin = koreBinaryPath {
                        HStack(spacing: 10) {
                            Image(systemName: "terminal.fill")
                                .foregroundStyle(.green)
                                .frame(width: 18)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(SettingsL10n.tr("settings.integrations.agents.cli_title"))
                                    .font(.system(size: 13, weight: .medium))
                                Text("\(bin) · \(acpAvailable ? SettingsL10n.tr("settings.integrations.agents.acp_ready") : SettingsL10n.tr("settings.integrations.agents.acp_unavailable"))")
                                    .font(.caption2.monospaced())
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                            Spacer()
                            statusPill(
                                installed: true,
                                trueText: SettingsL10n.tr("settings.integrations.agents.available"),
                                falseText: SettingsL10n.tr("settings.integrations.agents.missing")
                            )
                        }
                    }

                    ForEach(agentChecks) { item in
                        SettingsCardDivider(verticalPadding: 8)
                        HStack(spacing: 10) {
                            KoreAgentBrandIcon(provider: item.id, size: 16)
                                .frame(width: 18)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(koreHighlightedText(SettingsL10n.tr(item.titleKey), query: highlightQuery))
                                    .font(.system(size: 13))
                                Text(item.detail)
                                    .font(.caption2.monospaced())
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                            Spacer(minLength: 8)
                            statusPill(
                                installed: item.installed,
                                trueText: SettingsL10n.tr("settings.integrations.agents.installed"),
                                falseText: SettingsL10n.tr("settings.integrations.agents.not_found")
                            )
                        }
                    }

                    if let setupOutput, !setupOutput.isEmpty {
                        SettingsCardDivider(verticalPadding: 8)
                        Text(setupOutput)
                            .font(.caption2.monospaced())
                            .foregroundStyle(setupFailed ? .red : .secondary)
                            .textSelection(.enabled)
                            .padding(8)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                }
            }
            .id("integrations.agents.install")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "integrations.agents.install"))
            .settingsStaggeredCard(index: 0)

            // 2. macOS Privacy Permissions
            VStack(alignment: .leading, spacing: 8) {
                SettingsSectionHeader(
                    title: SettingsL10n.tr("settings.integrations.privacy.header"),
                    subtitle: SettingsL10n.tr("settings.integrations.privacy.footer")
                )
                SettingsGroupedCard {
                    ForEach(Array(privacyChecks.enumerated()), id: \.element.id) { idx, perm in
                        if idx > 0 {
                            SettingsCardDivider(verticalPadding: 9)
                        }
                        HStack(spacing: 10) {
                            Image(systemName: perm.granted ? "checkmark.shield.fill" : "exclamationmark.shield")
                                .foregroundStyle(perm.granted ? .green : .orange)
                                .frame(width: 18)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(koreHighlightedText(SettingsL10n.tr(perm.titleKey), query: highlightQuery))
                                    .font(.system(size: 13))
                                Text(SettingsL10n.tr(perm.detailKey))
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(.secondary)
                            }
                            Spacer(minLength: 8)
                            let statusLabel = SettingsL10n.tr(perm.statusKey)
                            statusPill(installed: perm.granted, trueText: statusLabel, falseText: statusLabel)
                            Button(SettingsL10n.tr("settings.integrations.privacy.open_system")) {
                                if let url = URL(string: perm.systemSettingsURL) {
                                    NSWorkspace.shared.open(url)
                                }
                            }
                            .controlSize(.small)
                        }
                    }
                }
            }
            .id("integrations.permissions.privacy")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "integrations.permissions.privacy"))
            .settingsStaggeredCard(index: 1)
        }
        .id("integrations-lang-\(lang.resolvedLanguageCode)")
        .onAppear { refreshAll() }
    }

    private func statusPill(installed: Bool, trueText: String, falseText: String) -> some View {
        Text(installed ? trueText : falseText)
            .font(.caption2.weight(.semibold))
            .padding(.horizontal, 7)
            .padding(.vertical, 2)
            .background((installed ? Color.green : Color.secondary).opacity(0.16), in: Capsule())
            .foregroundStyle(installed ? .green : .secondary)
    }

    private func refreshAll() {
        let fm = FileManager.default
        let home = fm.homeDirectoryForCurrentUser.path

        let universalPath = "\(home)/.agents/skills/kore/SKILL.md"
        let claudeSkillPath = "\(home)/.claude/skills/kore"
        let claudeSettingsPath = "\(home)/.claude/settings.json"
        let codexHooksPath = "\(home)/.codex/hooks.json"
        let geminiSkillPath = "\(home)/.gemini/skills/kore"

        let claudeSettingsHasKore: Bool = {
            guard let text = try? String(contentsOfFile: claudeSettingsPath, encoding: .utf8) else { return false }
            return text.localizedCaseInsensitiveContains("kore")
        }()

        agentChecks = [
            IntegrationCheck(
                id: "shell",
                titleKey: "settings.integrations.agents.universal",
                detail: "~/.agents/skills/kore/SKILL.md",
                path: universalPath,
                installed: fm.fileExists(atPath: universalPath)
            ),
            IntegrationCheck(
                id: "claude",
                titleKey: "settings.integrations.agents.claude",
                detail: "~/.claude/skills/kore · ~/.claude/settings.json",
                path: claudeSkillPath,
                installed: fm.fileExists(atPath: claudeSkillPath) || claudeSettingsHasKore
            ),
            IntegrationCheck(
                id: "codex",
                titleKey: "settings.integrations.agents.codex",
                detail: "~/.codex/hooks.json",
                path: codexHooksPath,
                installed: fm.fileExists(atPath: codexHooksPath)
            ),
            IntegrationCheck(
                id: "gemini",
                titleKey: "settings.integrations.agents.gemini",
                detail: "~/.gemini/skills/kore",
                path: geminiSkillPath,
                installed: fm.fileExists(atPath: geminiSkillPath)
            ),
        ]

        let foundBin = Self.locateKoreBinary()
        koreBinaryPath = foundBin
        acpAvailable = foundBin != nil

        let axTrusted = AXIsProcessTrusted()
        let screenGranted = CGPreflightScreenCaptureAccess()
        let sshDir = "\(home)/.ssh"
        let sshReadable = fm.isReadableFile(atPath: sshDir)
        let cameraStatus = AVCaptureDevice.authorizationStatus(for: .video)
        let cameraGranted = (cameraStatus == .authorized)
        let cameraStatusKey: String = switch cameraStatus {
        case .authorized: "settings.integrations.privacy.granted"
        case .denied: "settings.integrations.privacy.denied"
        case .restricted: "settings.integrations.privacy.restricted"
        case .notDetermined: "settings.integrations.privacy.not_requested"
        @unknown default: "settings.integrations.privacy.unknown"
        }

        privacyChecks = [
            PrivacyCheck(
                id: "accessibility",
                titleKey: "settings.integrations.privacy.ax_title",
                detailKey: "settings.integrations.privacy.ax_desc",
                statusKey: axTrusted ? "settings.integrations.privacy.granted" : "settings.integrations.privacy.not_granted",
                granted: axTrusted,
                systemSettingsURL: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            ),
            PrivacyCheck(
                id: "screen_recording",
                titleKey: "settings.integrations.privacy.screen_title",
                detailKey: "settings.integrations.privacy.screen_desc",
                statusKey: screenGranted ? "settings.integrations.privacy.granted" : "settings.integrations.privacy.not_granted",
                granted: screenGranted,
                systemSettingsURL: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            ),
            PrivacyCheck(
                id: "ssh_access",
                titleKey: "settings.integrations.privacy.ssh_title",
                detailKey: "settings.integrations.privacy.ssh_desc",
                statusKey: sshReadable ? "settings.integrations.privacy.readable" : "settings.integrations.privacy.not_accessible",
                granted: sshReadable,
                systemSettingsURL: "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"
            ),
            PrivacyCheck(
                id: "camera",
                titleKey: "settings.integrations.privacy.camera_title",
                detailKey: "settings.integrations.privacy.camera_desc",
                statusKey: cameraStatusKey,
                granted: cameraGranted,
                systemSettingsURL: "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera"
            ),
        ]
    }

    private static func locateKoreBinary() -> String? {
        let fm = FileManager.default
        let home = fm.homeDirectoryForCurrentUser.path
        var searchDirs = (ProcessInfo.processInfo.environment["PATH"] ?? "")
            .split(separator: ":")
            .map(String.init)
        searchDirs.append(contentsOf: [
            "\(home)/.cargo/bin",
            "\(home)/.local/bin",
            "/opt/homebrew/bin",
            "/usr/local/bin",
        ])
        for dir in searchDirs where !dir.isEmpty {
            let candidate = (dir as NSString).appendingPathComponent("kore")
            if fm.isExecutableFile(atPath: candidate) {
                return candidate
            }
        }
        return nil
    }

    private func runSkillSetup() async {
        guard let bin = koreBinaryPath else { return }
        runningSetup = true
        setupOutput = nil
        setupFailed = false
        defer { runningSetup = false }

        let result: (Int32, String) = await Task.detached(priority: .userInitiated) {
            let proc = Process()
            proc.executableURL = URL(fileURLWithPath: bin)
            proc.arguments = ["skill", "setup"]
            let pipe = Pipe()
            proc.standardOutput = pipe
            proc.standardError = pipe
            do {
                try proc.run()
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                proc.waitUntilExit()
                let text = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
                return (proc.terminationStatus, text)
            } catch {
                return (-1, error.localizedDescription)
            }
        }.value

        setupFailed = (result.0 != 0)
        if result.0 == -1 {
            setupOutput = SettingsL10n.tr("settings.integrations.agents.run_failed", bin, result.1)
        } else if result.1.isEmpty {
            setupOutput = SettingsL10n.tr("settings.integrations.agents.exit_code", result.0)
        } else {
            setupOutput = result.1
        }
        refreshAll()
    }
}
#endif
