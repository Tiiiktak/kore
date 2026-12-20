#if os(macOS)
import AppKit
import ApplicationServices
import AVFoundation
import CoreGraphics
import SwiftUI
import KoreDesign

// MARK: - Integrations & Permissions View (100% Real Live Checks & Actions)

struct KoreSettingsIntegrationsView: View {
    let highlightQuery: String
    let spotlightID: String?

    struct IntegrationCheck: Identifiable {
        let id: String
        let title: String
        let detail: String
        let path: String
        let installed: Bool
    }

    struct PrivacyCheck: Identifiable {
        let id: String
        let title: String
        let detail: String
        let statusLabel: String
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
        Group {
            // 1. Coding Agents (Universal Skill, Hooks & ACP)
            Section {
                HStack(spacing: 8) {
                    Button {
                        Task { await runSkillSetup() }
                    } label: {
                        if runningSetup {
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text("Running kore skill setup…")
                            }
                        } else {
                            Label("Setup All Agents (kore skill setup)", systemImage: "wand.and.stars")
                        }
                    }
                    .koreGlassButton(prominent: true)
                    .disabled(runningSetup || koreBinaryPath == nil)

                    Spacer()

                    Button {
                        refreshAll()
                    } label: {
                        Label("Refresh Status", systemImage: "arrow.clockwise")
                    }
                    .controlSize(.small)
                }
                .padding(.vertical, 2)

                if koreBinaryPath == nil {
                    Label("`kore` CLI was not found in PATH, /opt/homebrew/bin, /usr/local/bin, or ~/.cargo/bin.", systemImage: "exclamationmark.triangle")
                        .font(.caption)
                        .foregroundStyle(.orange)
                } else if let bin = koreBinaryPath {
                    HStack(spacing: 8) {
                        Image(systemName: "terminal.fill")
                            .foregroundStyle(.green)
                            .frame(width: 18)
                        VStack(alignment: .leading, spacing: 1) {
                            Text("kore CLI & ACP Bridge")
                                .font(.body.weight(.medium))
                            Text("\(bin) · \(acpAvailable ? "kore acp ready" : "kore acp unavailable")")
                                .font(.caption2.monospaced())
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        statusPill(installed: true, trueText: "Available", falseText: "Missing")
                    }
                }

                ForEach(agentChecks) { item in
                    HStack(spacing: 10) {
                        KoreAgentBrandIcon(provider: item.id, size: 16)
                            .frame(width: 18)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(koreHighlightedText(item.title, query: highlightQuery))
                                .font(.body)
                            Text(item.detail)
                                .font(.caption2.monospaced())
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                        Spacer(minLength: 8)
                        statusPill(installed: item.installed, trueText: "Installed", falseText: "Not Found")
                    }
                    .padding(.vertical, 2)
                }

                if let setupOutput, !setupOutput.isEmpty {
                    Text(setupOutput)
                        .font(.caption2.monospaced())
                        .foregroundStyle(setupFailed ? .red : .secondary)
                        .textSelection(.enabled)
                        .padding(8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
            } header: {
                Text("Coding Agents (Universal Skill, Hooks & ACP)")
            } footer: {
                Text("Inspects ~/.agents/skills/kore, Claude Code, Codex, and Gemini integrations on this Mac.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .id("integrations.agents.install")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "integrations.agents.install"))

            // 2. macOS Privacy Permissions
            Section {
                ForEach(privacyChecks) { perm in
                    HStack(spacing: 10) {
                        Image(systemName: perm.granted ? "checkmark.shield.fill" : "exclamationmark.shield")
                            .foregroundStyle(perm.granted ? .green : .orange)
                            .frame(width: 18)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(koreHighlightedText(perm.title, query: highlightQuery))
                                .font(.body)
                            Text(perm.detail)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        Spacer(minLength: 8)
                        statusPill(installed: perm.granted, trueText: perm.statusLabel, falseText: perm.statusLabel)
                        Button("Open System Settings") {
                            if let url = URL(string: perm.systemSettingsURL) {
                                NSWorkspace.shared.open(url)
                            }
                        }
                        .controlSize(.small)
                    }
                    .padding(.vertical, 2)
                }
            } header: {
                Text("macOS Privacy Permissions")
            } footer: {
                Text("Grant permissions in macOS System Settings if you use global hotkeys, screen capture, QR camera scanning, or SSH key discovery.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .id("integrations.permissions.privacy")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "integrations.permissions.privacy"))
        }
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
                title: "Universal Agent Skill",
                detail: "~/.agents/skills/kore/SKILL.md",
                path: universalPath,
                installed: fm.fileExists(atPath: universalPath)
            ),
            IntegrationCheck(
                id: "claude",
                title: "Claude Code Skill & Hooks",
                detail: "~/.claude/skills/kore · ~/.claude/settings.json",
                path: claudeSkillPath,
                installed: fm.fileExists(atPath: claudeSkillPath) || claudeSettingsHasKore
            ),
            IntegrationCheck(
                id: "codex",
                title: "Codex Hooks",
                detail: "~/.codex/hooks.json",
                path: codexHooksPath,
                installed: fm.fileExists(atPath: codexHooksPath)
            ),
            IntegrationCheck(
                id: "gemini",
                title: "Gemini CLI Skill",
                detail: "~/.gemini/skills/kore",
                path: geminiSkillPath,
                installed: fm.fileExists(atPath: geminiSkillPath)
            ),
        ]

        let foundBin = Self.locateKoreBinary()
        koreBinaryPath = foundBin
        acpAvailable = foundBin != nil

        // Real macOS Privacy Permissions
        let axTrusted = AXIsProcessTrusted()
        let screenGranted = CGPreflightScreenCaptureAccess()
        let sshDir = "\(home)/.ssh"
        let sshReadable = fm.isReadableFile(atPath: sshDir)
        let cameraStatus = AVCaptureDevice.authorizationStatus(for: .video)
        let cameraGranted = (cameraStatus == .authorized)
        let cameraLabel: String = switch cameraStatus {
        case .authorized: "Granted"
        case .denied: "Denied"
        case .restricted: "Restricted"
        case .notDetermined: "Not Requested"
        @unknown default: "Unknown"
        }

        privacyChecks = [
            PrivacyCheck(
                id: "accessibility",
                title: "Accessibility",
                detail: "Allows global hotkeys and cross-window automation.",
                statusLabel: axTrusted ? "Granted" : "Not Granted",
                granted: axTrusted,
                systemSettingsURL: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            ),
            PrivacyCheck(
                id: "screen_recording",
                title: "Screen Recording",
                detail: "Allows window thumbnails and diagnostic snapshots.",
                statusLabel: screenGranted ? "Granted" : "Not Granted",
                granted: screenGranted,
                systemSettingsURL: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            ),
            PrivacyCheck(
                id: "ssh_access",
                title: "SSH Configuration (~/.ssh)",
                detail: "Reads ~/.ssh/config and known_hosts for ssh:// and mosh:// tunnels.",
                statusLabel: sshReadable ? "Readable" : "Not Accessible",
                granted: sshReadable,
                systemSettingsURL: "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"
            ),
            PrivacyCheck(
                id: "camera",
                title: "Camera",
                detail: "Used when scanning pairing QR codes directly from this Mac.",
                statusLabel: cameraLabel,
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
                proc.waitUntilExit()
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                let text = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
                return (proc.terminationStatus, text.isEmpty ? "Completed with exit code \(proc.terminationStatus)." : text)
            } catch {
                return (-1, "Failed to run \(bin) skill setup: \(error.localizedDescription)")
            }
        }.value

        setupFailed = (result.0 != 0)
        setupOutput = result.1
        refreshAll()
    }
}
#endif
