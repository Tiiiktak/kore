#if os(iOS)
import Foundation
import SwiftUI
import UIKit
import Combine
import OSLog
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Saved remote hosts on iOS: `KoreHostStore` profiles (metadata in
/// `UserDefaults`, bearer tokens in the Keychain through
/// `KoreSystemKeychainStore`), the `kore://pair` claim through
/// `KorePairingClient`, and certificate pinning through `KoreTLSPin`.
/// This type only adapts them to the shell; it stores nothing itself.
@MainActor
final class IOSHostStore: ObservableObject {
    static let shared = IOSHostStore()

    enum HostError: LocalizedError, Equatable {
        case unsupportedTransport(String)
        case pairingNeedsAddress

        var errorDescription: String? {
            switch self {
            case .unsupportedTransport(let kind):
                return "\(kind) hosts connect from the Mac app. On iPhone and iPad, use http://, https://, or relay://."
            case .pairingNeedsAddress:
                return "Enter the host's address to pair with a code."
            }
        }
    }

    let store: KoreHostStore
    @Published private(set) var hosts: [KoreHostProfile] = []
    /// The host the model is connected to, or connecting to.
    @Published private(set) var activeHostID: String?

    init(store: KoreHostStore = KoreHostStore(keychainService: "com.kore.client.ios.hosts")) {
        self.store = store
        reload()
    }

    func reload() {
        let list = store.list()
        if hosts.map(\.id) != list.map(\.id) || hosts != list { hosts = list }
    }

    var defaultHost: KoreHostProfile? { store.defaultHost() }
    var activeHost: KoreHostProfile? { activeHostID.flatMap(store.host(id:)) }
    var hasSavedHost: Bool { !hosts.isEmpty }

    /// Adds or edits a host. `endpoint` is any `KoreEndpointSpec` spelling
    /// (`https://host:port#sha256:…` carries its pin); `fingerprint` is a
    /// `sha256:` or `spki-sha256:` pin. An empty token removes the saved one;
    /// nil keeps it.
    @discardableResult
    func save(id: String? = nil, label: String, endpoint: String, fingerprint: String?,
              token: String?, makeDefault: Bool = true) throws -> KoreHostProfile {
        let spec = try KoreEndpointSpec.parseOrHostPort(endpoint)
        switch spec {
        case .http, .relay: break
        default: throw HostError.unsupportedTransport(spec.transportKind.rawValue)
        }
        let existing = id.flatMap(store.host(id:))
        var profile = existing ?? KoreHostProfile(label: label, endpoints: [endpoint])
        profile.label = label
        profile.endpoints = [endpoint] + (existing?.endpoints.dropFirst().filter { $0 != endpoint } ?? [])
        let pin = fingerprint?.trimmingCharacters(in: .whitespacesAndNewlines)
        profile.tlsFingerprint = (pin?.isEmpty ?? true) ? nil : pin
        profile.preferredTransport = nil
        profile.isDefault = makeDefault || (existing?.isDefault ?? false)
        let saved = try store.upsert(profile, token: token)
        reload()
        return saved
    }

    func remove(id: String) throws {
        try store.remove(id: id)
        if activeHostID == id { activeHostID = nil }
        reload()
    }

    func removeAll() {
        for host in store.list() { try? store.remove(id: host.id) }
        activeHostID = nil
        reload()
    }

    func token(for host: KoreHostProfile) -> String {
        (try? store.token(forHostID: host.id)) ?? ""
    }

    /// Returns all routes this iOS device can attempt in failover priority order (`http`, `https`, `relay`).
    func supportedRoutes(of host: KoreHostProfile) -> [KoreHostRoute] {
        KoreHostRoute.prioritizedRoutes(for: host).filter {
            switch $0 {
            case .direct, .relay: return true
            default: return false
            }
        }
    }

    /// Loads one route of `host` into the model's connection fields.
    @discardableResult
    func prepare(_ model: WorkspaceModel, with host: KoreHostProfile, route: KoreHostRoute? = nil) -> Bool {
        let chosen = route ?? supportedRoutes(of: host).first
        guard let chosen else {
            model.error = HostError.unsupportedTransport(host.preferredTransport?.rawValue ?? "this").localizedDescription
            return false
        }
        switch chosen {
        case .direct(let url, let pin):
            model.address = url.absoluteString
            model.relayHostID = nil
            model.tlsPin = pin
        case .relay(let spec, let pin):
            guard let url = spec.baseURL else { return false }
            model.address = url.absoluteString
            model.relayHostID = spec.hostID
            model.tlsPin = pin
        default:
            return false
        }
        model.token = token(for: host)
        activeHostID = host.id
        return true
    }

    /// Connects to `host` with multi-endpoint failover and triggers `model.trustPrompt`
    /// if an unpinned HTTPS server presents an untrusted certificate.
    func connect(_ model: WorkspaceModel, to host: KoreHostProfile) async {
        let routes = supportedRoutes(of: host)
        guard !routes.isEmpty else {
            model.error = HostError.unsupportedTransport(host.preferredTransport?.rawValue ?? "this").localizedDescription
            return
        }
        for route in routes {
            guard prepare(model, with: host, route: route) else { continue }
            await model.connect()
            if model.connected {
                try? store.markConnected(id: host.id)
                try? store.setDefault(id: host.id)
                reload()
                return
            }
            if let pin = model.lastUntrustedCertificate, host.tlsPin == nil {
                model.trustPrompt = KoreTrustPrompt(
                    hostID: host.id,
                    hostName: host.label,
                    address: host.primaryEndpoint ?? model.address,
                    pin: pin
                )
                return
            }
        }
    }

    func didDisconnect() { activeHostID = nil }

    /// Claims a pairing: a full `kore://pair?…` URI, or a bare code typed
    /// with the host's address (and its pin for a self-signed https host).
    /// Saves the returned host with its scoped token and makes it default.
    func pair(input: String, address: String?, fingerprint: String?, label: String?,
              client: KorePairingClient = KorePairingClient()) async throws -> KoreHostProfile {
        let trimmed = input.trimmingCharacters(in: .whitespacesAndNewlines)
        let uri: KorePairingURI
        if trimmed.lowercased().hasPrefix("kore://") {
            uri = try KorePairingURI(parsing: trimmed)
        } else {
            guard let address = address?.trimmingCharacters(in: .whitespacesAndNewlines), !address.isEmpty else {
                throw HostError.pairingNeedsAddress
            }
            let fp = fingerprint?.trimmingCharacters(in: .whitespacesAndNewlines)
            // Round-trip through the parser so a typed code, address and pin
            // get the same validation as a pasted link.
            let typed = KorePairingURI(addrs: [address], code: trimmed, fp: (fp?.isEmpty ?? true) ? nil : fp)
            uri = try KorePairingURI(parsing: typed.uriString)
        }
        let result = try await client.claimPairing(
            uri: uri,
            deviceName: UIDevice.current.name,
            clientKind: WorkspaceModel.clientKind,
            labelOverride: label?.isEmpty == false ? label : nil
        )
        var profile = result.profile
        profile.isDefault = true
        // Re-pairing a host replaces its profile rather than failing on the label.
        if let existing = store.list().first(where: {
            ($0.hostID != nil && $0.hostID == profile.hostID) || $0.label.caseInsensitiveCompare(profile.label) == .orderedSame
        }) {
            profile = KoreHostProfile(id: existing.id, label: profile.label, endpoints: profile.endpoints,
                                      tlsFingerprint: profile.tlsFingerprint, hostID: profile.hostID,
                                      preferredTransport: profile.preferredTransport, isDefault: true,
                                      lastConnectedAt: profile.lastConnectedAt, createdAt: existing.createdAt)
        }
        let saved = try store.upsert(profile, token: result.token)
        reload()
        return saved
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
        guard !userDisconnected, !model.connected, IOSHostStore.shared.defaultHost != nil else {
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
           let saved = IOSHostStore.shared.activeHost ?? IOSHostStore.shared.defaultHost {
            IOSHostStore.shared.prepare(model, with: saved)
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
              IOSHostStore.shared.defaultHost != nil else {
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
                if let saved = IOSHostStore.shared.activeHost ?? IOSHostStore.shared.defaultHost {
                    guard IOSHostStore.shared.prepare(model, with: saved) else { return }
                } else if model.address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    return
                }

                await model.connect()
                if model.connected {
                    if let id = IOSHostStore.shared.activeHostID { try? IOSHostStore.shared.store.markConnected(id: id) }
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
        static let appearanceStyle = "KoreIOSAppearanceStyle"
        static let terminalFontSize = "KoreIOSTerminalFontSize"
    }

    @Published var appearance: Appearance {
        didSet { UserDefaults.standard.set(appearance.rawValue, forKey: Keys.appearance) }
    }

    @Published var appearanceStyle: KoreAppearanceStyle {
        didSet { UserDefaults.standard.set(appearanceStyle.rawValue, forKey: Keys.appearanceStyle) }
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

        let rawStyle = UserDefaults.standard.string(forKey: Keys.appearanceStyle) ?? KoreAppearanceStyle.glass.rawValue
        self.appearanceStyle = KoreAppearanceStyle(rawValue: rawStyle) ?? .glass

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
