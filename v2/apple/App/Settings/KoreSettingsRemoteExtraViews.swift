#if os(macOS)
import AppKit
import SwiftUI
import UserNotifications
import KoreDesign
import KoreProtocol

// MARK: - Notifications Testing Content (100% Bilingual)

struct KoreSettingsNotificationsTestingContent: View {
    @ObservedObject private var actions = WorkspaceActions.shared
    @ObservedObject private var modelBridge = KoreSettingsModelBridge.shared
    @ObservedObject private var lang = SettingsLanguageStore.shared

    @State private var sendingLocal = false
    @State private var sendingWebhook = false
    @State private var toastMessage: String?
    @State private var notifyConfig: KoreNotifyConfig?

    private var model: WorkspaceModel? { modelBridge.model ?? actions.model }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(SettingsL10n.tr("settings.notifications.test.desktop_title"))
                        .font(.system(size: 13))
                    Text(SettingsL10n.tr("settings.notifications.test.desktop_desc"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button {
                    Task { await sendLocalTestNotification() }
                } label: {
                    if sendingLocal {
                        ProgressView().controlSize(.small)
                    } else {
                        Label(SettingsL10n.tr("settings.notifications.test.desktop_btn"), systemImage: "bell.badge")
                    }
                }
                .koreGlassButton(prominent: true)
                .disabled(sendingLocal)
            }

            if let model, model.connected, let api = model.objectAPI {
                SettingsCardDivider()

                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(SettingsL10n.tr("settings.notifications.test.webhook_title"))
                            .font(.system(size: 13))
                        Text(webhookSubtitle)
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button {
                        Task {
                            sendingWebhook = true
                            defer { sendingWebhook = false }
                            do {
                                _ = try await api.sendTestNotification(
                                    title: SettingsL10n.tr("settings.notifications.test.notif_title"),
                                    body: SettingsL10n.tr("settings.notifications.test.notif_body")
                                )
                                showToast(SettingsL10n.tr("settings.notifications.test.webhook_sent"))
                            } catch {
                                showToast(SettingsL10n.tr("settings.notifications.test.webhook_failed", WorkspaceModel.message(error)))
                            }
                        }
                    } label: {
                        if sendingWebhook {
                            ProgressView().controlSize(.small)
                        } else {
                            Text(SettingsL10n.tr("settings.notifications.test.webhook_btn"))
                        }
                    }
                    .controlSize(.small)
                    .disabled(sendingWebhook)
                }
            }

            if let toastMessage {
                SettingsCardDivider(verticalPadding: 10)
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
        }
        .id("notif-test-lang-\(lang.resolvedLanguageCode)")
        .task(id: model?.connected) {
            if let api = model?.objectAPI {
                notifyConfig = try? await api.notifyConfig()
            }
        }
    }

    private var webhookSubtitle: String {
        if let cfg = notifyConfig {
            return cfg.enabled
                ? SettingsL10n.tr("settings.notifications.test.webhook_configured", cfg.channels.count)
                : SettingsL10n.tr("settings.notifications.test.webhook_disabled")
        }
        return SettingsL10n.tr("settings.notifications.test.webhook_default")
    }

    private func sendLocalTestNotification() async {
        sendingLocal = true
        defer { sendingLocal = false }
        guard Bundle.main.bundleIdentifier != nil, Bundle.main.bundleURL.pathExtension == "app" else {
            NSSound.beep()
            showToast(SettingsL10n.tr("settings.notifications.test.unbundled"))
            return
        }
        let center = UNUserNotificationCenter.current()
        do {
            let granted = try await center.requestAuthorization(options: [.alert, .sound, .badge])
            guard granted else {
                showToast(SettingsL10n.tr("settings.notifications.test.denied"))
                return
            }
            let content = UNMutableNotificationContent()
            content.title = SettingsL10n.tr("settings.notifications.test.notif_title")
            content.body = SettingsL10n.tr("settings.notifications.test.notif_body")
            content.sound = .default
            let request = UNNotificationRequest(identifier: "kore.test.\(UUID().uuidString)", content: content, trigger: nil)
            try await center.add(request)
            showToast(SettingsL10n.tr("settings.notifications.test.delivered"))
        } catch {
            NSSound.beep()
            showToast(SettingsL10n.tr("settings.notifications.test.fallback", error.localizedDescription))
        }
    }

    private func showToast(_ message: String) {
        withAnimation(.easeInOut(duration: 0.2)) {
            toastMessage = message
        }
    }
}

// MARK: - Terminal Trusted Link Schemes Content (Persisted Allowlist, 100% Bilingual)

struct KoreSettingsTrustedLinksContent: View {
    private static let defaultsKey = "kore.terminal.trustedLinkSchemes.v1"
    private static let defaultSchemes = ["https", "http", "mailto", "vscode", "cursor", "kore"]

    @ObservedObject private var lang = SettingsLanguageStore.shared
    @State private var schemes: [String] = []
    @State private var newScheme: String = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                TextField(SettingsL10n.tr("settings.terminal.trusted_links.placeholder"), text: $newScheme)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { addScheme() }
                Button(SettingsL10n.tr("settings.terminal.trusted_links.add")) { addScheme() }
                    .controlSize(.small)
                    .disabled(cleanedNewScheme.isEmpty)
            }

            if !schemes.isEmpty {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 108), spacing: 6)], alignment: .leading, spacing: 6) {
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
            }
        }
        .id("trusted-links-lang-\(lang.resolvedLanguageCode)")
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
