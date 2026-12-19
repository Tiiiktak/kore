#if os(iOS)
import Foundation
import Security
import SwiftUI
import KoreDesign
import KoreTerminalCore

/// Persists the remote server URL and bearer token exclusively in the iOS Keychain
/// (never in `UserDefaults`).
enum IOSConnectionKeychain {
    struct Credentials: Codable, Equatable, Sendable {
        let url: String
        let token: String
    }

    private static let service = "com.kore.client.ios.connection"
    private static let account = "default-host"

    static func save(url: String, token: String) {
        let trimmedURL = url.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedURL.isEmpty,
              let data = try? JSONEncoder().encode(Credentials(url: trimmedURL, token: token)) else {
            return
        }

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)

        var attributes = query
        attributes[kSecValueData as String] = data
        attributes[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        SecItemAdd(attributes as CFDictionary, nil)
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
