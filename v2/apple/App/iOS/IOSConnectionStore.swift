#if os(iOS)
import Foundation
import Security
import SwiftUI
import UIKit
import Combine
import OSLog
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Persists the remote server URL and bearer token exclusively in the iOS Keychain
/// (never in `UserDefaults`).
enum IOSConnectionKeychain {
    struct Credentials: Codable, Equatable, Sendable {
        let url: String
        let token: String
    }

    enum SaveError: LocalizedError, Equatable {
        case emptyURL
        case encodingFailed
        case keychain(OSStatus)

        var errorDescription: String? {
            switch self {
            case .emptyURL:
                return "Server address is empty."
            case .encodingFailed:
                return "Unable to encode connection credentials."
            case .keychain(let status):
                return "Connected, but couldn't save credentials to Keychain (OSStatus \(status))."
            }
        }
    }

    private static let service = "com.kore.client.ios.connection"
    private static let account = "default-host"
    private static let logger = Logger(subsystem: "com.kore.client.ios", category: "keychain")

    /// Saves or updates the credentials in the iOS Keychain without wiping existing entries
    /// if the write fails. Throws `SaveError` on failure so callers can display a visible error.
    static func save(url: String, token: String) throws {
        let trimmedURL = url.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedURL.isEmpty else {
            throw SaveError.emptyURL
        }
        guard let data = try? JSONEncoder().encode(Credentials(url: trimmedURL, token: token)) else {
            throw SaveError.encodingFailed
        }

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        let updates: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]

        let updateStatus = SecItemUpdate(query as CFDictionary, updates as CFDictionary)
        if updateStatus == errSecSuccess {
            return
        }
        if updateStatus != errSecItemNotFound {
            logger.error("Keychain update failed with OSStatus \(updateStatus)")
            throw SaveError.keychain(updateStatus)
        }

        var attributes = query
        attributes[kSecValueData as String] = data
        attributes[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let addStatus = SecItemAdd(attributes as CFDictionary, nil)
        guard addStatus == errSecSuccess else {
            logger.error("Keychain add failed with OSStatus \(addStatus)")
            throw SaveError.keychain(addStatus)
        }
    }

    static func load() -> Credentials? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess, let data = result as? Data else {
            return nil
        }
        return try? JSONDecoder().decode(Credentials.self, from: data)
    }

    static func clear() {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)
    }
}

/// Process-wide lifecycle coordinator so foreground recovery and launch auto-connect with
/// exponential backoff run once per app (never once per scene) and never reset a healthy stream.
@MainActor
final class IOSAppLifecycleCoordinator: ObservableObject {
    static let shared = IOSAppLifecycleCoordinator()

    @Published private(set) var isRetryingLaunchConnect = false

    private weak var model: WorkspaceModel?
    private var didBecomeActiveCancellable: AnyCancellable?
    private var launchConnectTask: Task<Void, Never>?
    private var launchConnectStarted = false
    private var userDisconnected = false

    private static let retryDelays: [TimeInterval] = [1, 2, 4, 8, 15, 30]

    private init() {
        didBecomeActiveCancellable = NotificationCenter.default
            .publisher(for: UIApplication.didBecomeActiveNotification)
            .sink { [weak self] _ in
                self?.handleDidBecomeActive()
            }
    }

    func install(model: WorkspaceModel) {
        self.model = model
    }

    /// Starts the initial Keychain auto-connect once per app launch. If it fails, retries
    /// with exponential backoff until connected, manually disconnected, or exhausted (and
    /// resumes again on foreground return).
    func startLaunchConnectIfNeeded(model: WorkspaceModel) {
        install(model: model)
        guard !launchConnectStarted else { return }
        launchConnectStarted = true

        // Let launch-argument auto-connect win when provided (e.g. E2E / simulator harness).
        if KoreAutoConnect.parse(arguments: ProcessInfo.processInfo.arguments) != nil {
            return
        }
        guard !userDisconnected, !model.connected, IOSConnectionKeychain.load() != nil else {
            return
        }
        startBackoffConnectLoop(immediate: true)
    }

    func markUserDisconnected() {
        userDisconnected = true
        cancelLaunchRetry()
    }

    func markUserConnecting() {
        userDisconnected = false
        cancelLaunchRetry()
    }

    func cancelLaunchRetry() {
        launchConnectTask?.cancel()
        launchConnectTask = nil
        isRetryingLaunchConnect = false
    }

    /// Immediately retries connecting using the current address/token or saved Keychain credentials.
    func retryNow() {
        guard let model, !model.connected, !model.busy else { return }
        userDisconnected = false
        if model.address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
           let saved = IOSConnectionKeychain.load() {
            model.address = saved.url
            model.token = saved.token
        }
        guard !model.address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        startBackoffConnectLoop(immediate: true)
    }

    /// Runs once per app when returning to the foreground:
    /// - When connected: reconnect and refresh ONLY if the terminal stream is `.failed` or `.reconnecting`.
    ///   Never resets a healthy (`.open` or `.connecting`) stream.
    /// - When disconnected: if credentials exist and the user didn't disconnect, retry connecting.
    private func handleDidBecomeActive() {
        guard let model else { return }

        if model.connected {
            switch model.terminalState {
            case .failed, .reconnecting:
                model.reconnectTerminal()
                Task { await model.refresh() }
            case .open, .connecting, .idle:
                break
            }
            return
        }

        guard !userDisconnected,
              !model.busy,
              !IOSWorkspaceActions.shared.anyConnectSheetPresented,
              KoreAutoConnect.parse(arguments: ProcessInfo.processInfo.arguments) == nil,
              IOSConnectionKeychain.load() != nil else {
            return
        }
        startBackoffConnectLoop(immediate: true)
    }

    private func startBackoffConnectLoop(immediate: Bool) {
        launchConnectTask?.cancel()
        launchConnectTask = Task { [weak self] in
            guard let self else { return }
            defer {
                if !Task.isCancelled {
                    self.isRetryingLaunchConnect = false
                    self.launchConnectTask = nil
                }
            }

            let maxAttempts = Self.retryDelays.count + 1
            for attempt in 0..<maxAttempts {
                guard !Task.isCancelled, !self.userDisconnected, let model = self.model else { return }
                if model.connected { return }

                if attempt > 0 || !immediate {
                    let delay = Self.retryDelays[min(max(attempt - (immediate ? 1 : 0), 0), Self.retryDelays.count - 1)]
                    self.isRetryingLaunchConnect = true
                    do {
                        try await Task.sleep(for: .seconds(delay))
                    } catch {
                        return
                    }
                }

                guard !Task.isCancelled, !self.userDisconnected, let model = self.model else { return }
                if model.connected { return }
                if IOSWorkspaceActions.shared.anyConnectSheetPresented {
                    // Don't overwrite fields while the user is editing in the Connect sheet.
                    return
                }
                if model.busy {
                    continue
                }
                if let saved = IOSConnectionKeychain.load() {
                    model.address = saved.url
                    model.token = saved.token
                } else if model.address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    return
                }

                await model.connect()
                if model.connected {
                    return
                }
            }
        }
    }
}

/// User preferences for the iOS shell (non-secret UI preferences only; server URL & token
/// are never stored here).
@MainActor
final class IOSPreferences: ObservableObject {
    static let shared = IOSPreferences()

    enum Appearance: String, CaseIterable, Identifiable {
        case system = "System"
        case light = "Light"
        case dark = "Dark"

        var id: String { rawValue }

        var colorScheme: ColorScheme? {
            switch self {
            case .system: return nil
            case .light: return .light
            case .dark: return .dark
            }
        }
    }

    private enum Keys {
        static let appearance = "KoreIOSAppearance"
        static let terminalFontSize = "KoreIOSTerminalFontSize"
    }

    @Published var appearance: Appearance {
        didSet { UserDefaults.standard.set(appearance.rawValue, forKey: Keys.appearance) }
    }

    @Published var baseFontSize: Double {
        didSet {
            let clamped = min(max(baseFontSize, 8), 32)
            if clamped != baseFontSize { baseFontSize = clamped; return }
            UserDefaults.standard.set(clamped, forKey: Keys.terminalFontSize)
        }
    }

    @Published var optionAsAlt: KoreOptionAsAlt {
        didSet { UserDefaults.standard.set(optionAsAlt.rawValue, forKey: KoreOptionAsAlt.defaultsKey) }
    }

    private init() {
        let rawAppearance = UserDefaults.standard.string(forKey: Keys.appearance) ?? Appearance.system.rawValue
        self.appearance = Appearance(rawValue: rawAppearance) ?? .system

        let storedSize = UserDefaults.standard.double(forKey: Keys.terminalFontSize)
        self.baseFontSize = storedSize >= 8 ? min(storedSize, 32) : 13

        self.optionAsAlt = KoreOptionAsAlt.current()
    }

    func terminalFont(offset: Double) -> KoreTerminalFontChoice {
        let size = min(max(baseFontSize + offset, 6), 72)
        return KoreTerminalFontChoice(name: nil, size: size)
    }
}

/// Compact floating banner displaying terminal WebSocket failure (with Reconnect CTA)
/// or active reconnection state on both iPhone and iPad.
struct IOSConnectionStatusBanner: View {
    @EnvironmentObject private var model: WorkspaceModel

    var body: some View {
        Group {
            if model.connected, case .failed(let message) = model.terminalState {
                HStack(spacing: 8) {
                    Image(systemName: "wifi.exclamationmark")
                        .foregroundStyle(.orange)
                    Text(message.isEmpty ? "Terminal stream disconnected" : "Disconnected: \(message)")
                        .font(.caption.weight(.medium))
                        .lineLimit(2)
                    Spacer(minLength: 4)
                    Button("Reconnect") {
                        model.reconnectTerminal()
                        Task { await model.refresh() }
                    }
                    .font(.caption.weight(.semibold))
                    .buttonStyle(.borderedProminent)
                    .controlSize(.mini)
                    .tint(Color(koreHex: KorePalette.ctaFill))
                }
                .foregroundStyle(.white)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(.orange.opacity(0.24), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(.orange.opacity(0.45), lineWidth: 0.5)
                )
            } else if model.connected, case .reconnecting = model.terminalState {
                HStack(spacing: 8) {
                    ProgressView()
                        .controlSize(.mini)
                        .tint(.white)
                    Text("Reconnecting terminal stream…")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.white.opacity(0.9))
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 7)
                .koreGlassSurface(.regular, in: .capsule)
                .environment(\.colorScheme, .dark)
            }
        }
    }
}
#endif
