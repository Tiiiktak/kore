import Foundation
#if canImport(Security) && !os(macOS)
import Security
#endif
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// Persistent bearer token storage abstraction (mockable for unit tests).
public protocol KoreKeychainStore: Sendable {
    func saveToken(_ token: String, forHostID hostID: String) throws
    func loadToken(forHostID hostID: String) throws -> String?
    func deleteToken(forHostID hostID: String) throws
}

public enum KoreHostStoreError: Error, Equatable, LocalizedError {
    case invalidLabel
    case duplicateLabel(String)
    case missingEndpoints
    case invalidEndpoint(String)
    case invalidFingerprint(String)
    case hostNotFound(String)
    case keychainFailure(Int32)
    case storageFailure(String)

    public var errorDescription: String? {
        switch self {
        case .invalidLabel: return "host label must be 1..64 non-control characters"
        case .duplicateLabel(let l): return "a host with label '\(l)' already exists"
        case .missingEndpoints: return "host requires at least one endpoint"
        case .invalidEndpoint(let e): return "invalid host endpoint: \(e)"
        case .invalidFingerprint(let f): return "invalid TLS fingerprint: \(f)"
        case .hostNotFound(let id): return "host not found: \(id)"
        case .keychainFailure(let status): return "credential store error (OSStatus \(status))"
        case .storageFailure(let reason): return "local host store error: \(reason)"
        }
    }
}

/// Thread-safe in-memory token store for deterministic unit tests.
public final class KoreInMemoryKeychainStore: KoreKeychainStore, @unchecked Sendable {
    private let lock = NSLock()
    private var tokens: [String: String] = [:]

    public init() {}

    public func saveToken(_ token: String, forHostID hostID: String) throws {
        lock.lock(); defer { lock.unlock() }
        tokens[hostID] = token
    }

    public func loadToken(forHostID hostID: String) throws -> String? {
        lock.lock(); defer { lock.unlock() }
        return tokens[hostID]
    }

    public func deleteToken(forHostID hostID: String) throws {
        lock.lock(); defer { lock.unlock() }
        tokens.removeValue(forKey: hostID)
    }

    public var count: Int {
        lock.lock(); defer { lock.unlock() }
        return tokens.count
    }
}

/// Local `0600` file-backed token store used on macOS (mirrors Rex's `0700`/`0600`
/// Application Support storage model and avoids macOS Keychain ACL prompts across
/// ad-hoc rebuilds).
public final class KoreFileTokenStore: KoreKeychainStore, @unchecked Sendable {
    public let fileURL: URL
    private let lock = NSLock()

    public init(fileURL: URL) {
        self.fileURL = fileURL
    }

    public func saveToken(_ token: String, forHostID hostID: String) throws {
        lock.lock(); defer { lock.unlock() }
        var map = loadMapLocked()
        map[hostID] = token
        try saveMapLocked(map)
    }

    public func loadToken(forHostID hostID: String) throws -> String? {
        lock.lock(); defer { lock.unlock() }
        return loadMapLocked()[hostID]
    }

    public func deleteToken(forHostID hostID: String) throws {
        lock.lock(); defer { lock.unlock() }
        var map = loadMapLocked()
        if map.removeValue(forKey: hostID) != nil {
            try saveMapLocked(map)
        }
    }

    private func loadMapLocked() -> [String: String] {
        guard let data = try? Data(contentsOf: fileURL),
              let decoded = try? JSONDecoder().decode([String: String].self, from: data) else {
            return [:]
        }
        return decoded
    }

    private func saveMapLocked(_ map: [String: String]) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try encoder.encode(map)
        try KorePrivateFileIO.writePrivateFile(data, to: fileURL)
    }
}

#if canImport(Security) && !os(macOS)
/// Production Apple Keychain store for Kore host bearer tokens on iOS/iPadOS.
public final class KoreSystemKeychainStore: KoreKeychainStore, @unchecked Sendable {
    public let service: String

    public init(service: String = "com.kore.hosts.tokens") {
        self.service = service
    }

    public func saveToken(_ token: String, forHostID hostID: String) throws {
        let data = Data(token.utf8)
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: hostID,
        ]
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let status = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            var addQuery = query
            addQuery[kSecValueData as String] = data
            addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            let addStatus = SecItemAdd(addQuery as CFDictionary, nil)
            guard addStatus == errSecSuccess else {
                throw KoreHostStoreError.keychainFailure(addStatus)
            }
        } else if status != errSecSuccess {
            throw KoreHostStoreError.keychainFailure(status)
        }
    }

    public func loadToken(forHostID hostID: String) throws -> String? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: hostID,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else {
            throw KoreHostStoreError.keychainFailure(status)
        }
        return String(data: data, encoding: .utf8)
    }

    public func deleteToken(forHostID hostID: String) throws {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: hostID,
        ]
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw KoreHostStoreError.keychainFailure(status)
        }
    }
}
#elseif os(macOS)
/// macOS compatibility wrapper backed by a `0600` local JSON file inside
/// `~/Library/Application Support/Kore/`. Never calls macOS Keychain APIs
/// (`SecItem*`), preventing SecurityAgent password prompts on launch/rebuild.
public final class KoreSystemKeychainStore: KoreKeychainStore, @unchecked Sendable {
    public let service: String
    private let backing: KoreFileTokenStore

    public init(service: String = "com.kore.hosts.tokens") {
        self.service = service
        let sanitized = KorePrivateFileIO.sanitizeFilenameComponent(service)
        let url = KoreHostStore.defaultAppSupportDirectory()
            .appendingPathComponent("tokens-\(sanitized).json", isDirectory: false)
        self.backing = KoreFileTokenStore(fileURL: url)
    }

    public func saveToken(_ token: String, forHostID hostID: String) throws {
        try backing.saveToken(token, forHostID: hostID)
    }

    public func loadToken(forHostID hostID: String) throws -> String? {
        try backing.loadToken(forHostID: hostID)
    }

    public func deleteToken(forHostID hostID: String) throws {
        try backing.deleteToken(forHostID: hostID)
    }
}
#endif

/// Atomic POSIX-private file writer (`0700` parent directory, `0600` file mode).
enum KorePrivateFileIO {
    static func writePrivateFile(_ data: Data, to fileURL: URL) throws {
        let dir = fileURL.deletingLastPathComponent()
        let fm = FileManager.default
        if !fm.fileExists(atPath: dir.path) {
            try fm.createDirectory(
                at: dir,
                withIntermediateDirectories: true,
                attributes: [.posixPermissions: 0o700]
            )
        }
        _ = chmod(dir.path, 0o700)

        let tmpURL = dir.appendingPathComponent(".\(fileURL.lastPathComponent).\(UUID().uuidString).tmp", isDirectory: false)
        // Create temp file directly with 0600 permissions so secrets are never world-readable even briefly.
        let fd = open(tmpURL.path, O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else {
            throw KoreHostStoreError.storageFailure("unable to create temporary file (\(errno))")
        }
        var writeFailed: Int32?
        data.withUnsafeBytes { rawBuf in
            guard let base = rawBuf.baseAddress else { return }
            var remaining = rawBuf.count
            var offset = 0
            while remaining > 0 {
                let written = write(fd, base.advanced(by: offset), remaining)
                if written < 0 {
                    if errno == EINTR { continue }
                    writeFailed = errno
                    break
                }
                offset += written
                remaining -= written
            }
        }
        _ = fchmod(fd, 0o600)
        _ = fsync(fd)
        _ = close(fd)

        if let err = writeFailed {
            try? fm.removeItem(at: tmpURL)
            throw KoreHostStoreError.storageFailure("unable to write hosts file (\(err))")
        }

        if rename(tmpURL.path, fileURL.path) != 0 {
            let err = errno
            try? fm.removeItem(at: tmpURL)
            throw KoreHostStoreError.storageFailure("unable to replace hosts file (\(err))")
        }
        _ = chmod(fileURL.path, 0o600)
    }

    static func sanitizeFilenameComponent(_ raw: String) -> String {
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-_."))
        let cleaned = raw.unicodeScalars.map { allowed.contains($0) ? Character($0) : "_" }
        let str = String(cleaned).trimmingCharacters(in: CharacterSet(charactersIn: "."))
        return str.isEmpty ? "default" : str
    }
}

/// Persistent multi-transport host profile metadata.
/// On macOS, profiles and tokens live in a `0600` JSON file inside
/// `~/Library/Application Support/Kore/hosts.json` (never Keychain).
/// On iOS, metadata is persisted in `UserDefaults` and tokens in iOS Keychain.
public struct KoreHostProfile: Codable, Sendable, Equatable, Identifiable {
    public let id: String
    public var label: String
    public var endpoints: [String]
    public var tlsFingerprint: String?
    public var hostID: String?
    public var preferredTransport: KoreTransportKind?
    public var isDefault: Bool
    public var lastConnectedAt: Date?
    public var createdAt: Date
    public var updatedAt: Date

    public init(
        id: String = "host:\(UUID().uuidString.lowercased())",
        label: String,
        endpoints: [String],
        tlsFingerprint: String? = nil,
        hostID: String? = nil,
        preferredTransport: KoreTransportKind? = nil,
        isDefault: Bool = false,
        lastConnectedAt: Date? = nil,
        createdAt: Date = Date(),
        updatedAt: Date = Date()
    ) {
        self.id = id
        self.label = label
        self.endpoints = endpoints
        self.tlsFingerprint = tlsFingerprint
        self.hostID = hostID
        self.preferredTransport = preferredTransport
        self.isDefault = isDefault
        self.lastConnectedAt = lastConnectedAt
        self.createdAt = createdAt
        self.updatedAt = updatedAt
    }

    public var primaryEndpoint: String? { endpoints.first }

    public var tlsPin: KoreTLSPin? {
        guard let fp = tlsFingerprint else { return nil }
        return try? KoreTLSPin(parsing: fp)
    }

    public func parsedEndpoints() -> [KoreEndpointSpec] {
        endpoints.compactMap { try? KoreEndpointSpec.parseOrHostPort($0) }
    }
}

/// On-disk `0600` JSON envelope stored at `~/Library/Application Support/Kore/hosts.json`.
private struct KoreLocalHostsFile: Codable {
    struct Entry: Codable {
        var profile: KoreHostProfile
        var token: String?
    }

    var version: Int = 2
    var hosts: [Entry] = []
    /// IDs of CLI hosts (`~/.config/kore/hosts.json`) already imported so user-deleted
    /// hosts are not silently resurrected on subsequent launches.
    var importedCLIHostIDs: [String] = []
    /// Whether legacy `UserDefaults` profiles have been migrated into this file.
    var migratedLegacyDefaults: Bool = false
}

/// Schema of Kore CLI's `~/.config/kore/hosts.json`.
private struct KoreCLIHostsFile: Decodable {
    struct Entry: Decodable {
        var id: String?
        var alias: String?
        var label: String?
        var url: String?
        var endpoints: [String]?
        var token: String?
        var tlsFingerprint: String?
        var hostID: String?
        var isDefault: Bool?
        var updatedAt: String?

        enum CodingKeys: String, CodingKey {
            case id, alias, label, url, endpoints, token
            case tlsFingerprint = "tls_fingerprint"
            case hostID = "host_id"
            case isDefault = "default"
            case updatedAt = "updated_at"
        }
    }

    var hosts: [Entry]?
}

/// Persistent multi-host profile store.
///
/// - **macOS default**: stores host profiles and bearer tokens in a `0600` local JSON file
///   (`~/Library/Application Support/Kore/hosts.json`) and seamlessly migrates CLI profiles
///   from `~/.config/kore/hosts.json` and legacy `UserDefaults` metadata without ever
///   calling macOS Keychain (`SecItem*`).
/// - **iOS / injected-keychain tests**: stores metadata in `UserDefaults` and tokens in
///   the provided `KoreKeychainStore`.
public final class KoreHostStore: @unchecked Sendable {
    public static let defaultStorageKey = "com.kore.hosts.profiles.v2"

    private enum Backend {
        case defaultsAndKeychain(defaults: UserDefaults, storageKey: String, keychain: any KoreKeychainStore)
        case localFile(fileURL: URL, cliHostsURL: URL?, legacyDefaults: UserDefaults?, legacyStorageKey: String)
    }

    private let lock = NSLock()
    private let backend: Backend
    private let encoder: JSONEncoder = {
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        enc.dateEncodingStrategy = .iso8601
        return enc
    }()
    private let decoder: JSONDecoder = {
        let dec = JSONDecoder()
        dec.dateDecodingStrategy = .iso8601
        return dec
    }()
    private let legacyDecoder = JSONDecoder()

    /// Location of the local `0600` JSON file when using file-backed persistence.
    public var storageFileURL: URL? {
        if case .localFile(let url, _, _, _) = backend { return url }
        return nil
    }

    /// Default Application Support directory (`~/Library/Application Support/Kore`).
    public static func defaultAppSupportDirectory() -> URL {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true).appendingPathComponent("Library/Application Support", isDirectory: true)
        return base.appendingPathComponent("Kore", isDirectory: true)
    }

    /// Default local hosts JSON path (`~/Library/Application Support/Kore/hosts.json`).
    public static func defaultLocalHostsFileURL() -> URL {
        defaultAppSupportDirectory().appendingPathComponent("hosts.json", isDirectory: false)
    }

    /// Default Kore CLI hosts file (`~/.config/kore/hosts.json`).
    public static func defaultCLIHostsFileURL() -> URL {
        URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true)
            .appendingPathComponent(".config/kore/hosts.json", isDirectory: false)
    }

    /// Explicit `UserDefaults` + `KoreKeychainStore` initializer (used by iOS and unit tests).
    public init(
        defaults: UserDefaults = .standard,
        storageKey: String = KoreHostStore.defaultStorageKey,
        keychain: any KoreKeychainStore
    ) {
        self.backend = .defaultsAndKeychain(defaults: defaults, storageKey: storageKey, keychain: keychain)
    }

    /// Local `0600` JSON file initializer (zero Keychain usage).
    /// Seamlessly imports `~/.config/kore/hosts.json` CLI profiles and any legacy
    /// `UserDefaults` metadata on first load without touching macOS Keychain.
    public init(
        fileURL: URL,
        cliHostsURL: URL? = nil,
        legacyDefaults: UserDefaults? = nil,
        legacyStorageKey: String = KoreHostStore.defaultStorageKey
    ) {
        self.backend = .localFile(
            fileURL: fileURL,
            cliHostsURL: cliHostsURL,
            legacyDefaults: legacyDefaults,
            legacyStorageKey: legacyStorageKey
        )
        lock.lock()
        migrateIntoLocalFileLockedIfNeeded()
        lock.unlock()
    }

    #if os(macOS)
    /// Default macOS initializer: uses `0600` local JSON storage inside
    /// `~/Library/Application Support/Kore/` and NEVER calls macOS Keychain.
    public convenience init(
        defaults: UserDefaults = .standard,
        storageKey: String = KoreHostStore.defaultStorageKey,
        keychainService: String = "com.kore.hosts.tokens"
    ) {
        let isDefaultService = (keychainService == "com.kore.hosts.tokens" && storageKey == KoreHostStore.defaultStorageKey)
        let fileURL: URL
        let cliURL: URL?
        if isDefaultService {
            fileURL = Self.defaultLocalHostsFileURL()
            cliURL = Self.defaultCLIHostsFileURL()
        } else {
            let safeName = KorePrivateFileIO.sanitizeFilenameComponent(keychainService)
            fileURL = Self.defaultAppSupportDirectory()
                .appendingPathComponent("hosts-\(safeName).json", isDirectory: false)
            cliURL = nil
        }
        self.init(
            fileURL: fileURL,
            cliHostsURL: cliURL,
            legacyDefaults: isDefaultService ? defaults : nil,
            legacyStorageKey: storageKey
        )
    }
    #elseif canImport(Security)
    public convenience init(
        defaults: UserDefaults = .standard,
        storageKey: String = KoreHostStore.defaultStorageKey,
        keychainService: String = "com.kore.hosts.tokens"
    ) {
        self.init(
            defaults: defaults,
            storageKey: storageKey,
            keychain: KoreSystemKeychainStore(service: keychainService)
        )
    }
    #endif

    public func list() -> [KoreHostProfile] {
        lock.lock(); defer { lock.unlock() }
        return loadProfilesLocked().sorted { $0.label.localizedCaseInsensitiveCompare($1.label) == .orderedAscending }
    }

    public func host(id: String) -> KoreHostProfile? {
        lock.lock(); defer { lock.unlock() }
        return loadProfilesLocked().first { $0.id == id }
    }

    public func host(label: String) -> KoreHostProfile? {
        lock.lock(); defer { lock.unlock() }
        let target = label.trimmingCharacters(in: .whitespacesAndNewlines)
        return loadProfilesLocked().first { $0.label.caseInsensitiveCompare(target) == .orderedSame }
    }

    public func defaultHost() -> KoreHostProfile? {
        lock.lock(); defer { lock.unlock() }
        let all = loadProfilesLocked()
        return all.first { $0.isDefault } ?? all.first
    }

    @discardableResult
    public func upsert(_ profile: KoreHostProfile, token: String? = nil) throws -> KoreHostProfile {
        var clean = profile
        clean.label = profile.label.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.label.isEmpty, clean.label.count <= 64,
              !clean.label.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) else {
            throw KoreHostStoreError.invalidLabel
        }
        guard !clean.endpoints.isEmpty else {
            throw KoreHostStoreError.missingEndpoints
        }

        var normalizedEndpoints: [String] = []
        var embeddedPin: KoreTLSPin?
        for raw in clean.endpoints {
            let spec: KoreEndpointSpec
            do {
                spec = try KoreEndpointSpec.parseOrHostPort(raw)
            } catch {
                throw KoreHostStoreError.invalidEndpoint(raw)
            }
            if embeddedPin == nil { embeddedPin = spec.tlsPin }
            if case .http(let h) = spec {
                normalizedEndpoints.append(h.baseURLString)
            } else {
                normalizedEndpoints.append(spec.uriString)
            }
        }
        clean.endpoints = normalizedEndpoints

        if let rawFP = clean.tlsFingerprint?.trimmingCharacters(in: .whitespacesAndNewlines), !rawFP.isEmpty {
            do {
                clean.tlsFingerprint = try KoreTLSPin(parsing: rawFP).canonical
            } catch {
                throw KoreHostStoreError.invalidFingerprint(rawFP)
            }
        } else if let embeddedPin {
            clean.tlsFingerprint = embeddedPin.canonical
        } else {
            clean.tlsFingerprint = nil
        }

        if clean.preferredTransport == nil, let first = clean.endpoints.first,
           let spec = try? KoreEndpointSpec.parseOrHostPort(first) {
            clean.preferredTransport = spec.transportKind
        }
        clean.updatedAt = Date()

        lock.lock(); defer { lock.unlock() }

        switch backend {
        case let .defaultsAndKeychain(defaults, storageKey, keychain):
            var all = loadDefaultsProfilesLocked(defaults: defaults, storageKey: storageKey)
            if all.contains(where: { $0.id != clean.id && $0.label.caseInsensitiveCompare(clean.label) == .orderedSame }) {
                throw KoreHostStoreError.duplicateLabel(clean.label)
            }
            if clean.isDefault {
                for idx in all.indices { all[idx].isDefault = false }
            }
            if let existingIdx = all.firstIndex(where: { $0.id == clean.id }) {
                clean.createdAt = all[existingIdx].createdAt
                all[existingIdx] = clean
            } else {
                all.append(clean)
            }
            saveDefaultsProfilesLocked(all, defaults: defaults, storageKey: storageKey)

            if let token {
                let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
                if trimmed.isEmpty {
                    try keychain.deleteToken(forHostID: clean.id)
                } else {
                    try keychain.saveToken(trimmed, forHostID: clean.id)
                }
            }
            return clean

        case let .localFile(fileURL, _, _, _):
            var file = loadLocalFileLocked(at: fileURL)
            if file.hosts.contains(where: { $0.profile.id != clean.id && $0.profile.label.caseInsensitiveCompare(clean.label) == .orderedSame }) {
                throw KoreHostStoreError.duplicateLabel(clean.label)
            }
            if clean.isDefault {
                for idx in file.hosts.indices { file.hosts[idx].profile.isDefault = false }
            }
            let resolvedToken: String?
            if let token {
                let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
                resolvedToken = trimmed.isEmpty ? nil : trimmed
            } else {
                resolvedToken = file.hosts.first(where: { $0.profile.id == clean.id })?.token
            }
            if let existingIdx = file.hosts.firstIndex(where: { $0.profile.id == clean.id }) {
                clean.createdAt = file.hosts[existingIdx].profile.createdAt
                file.hosts[existingIdx] = KoreLocalHostsFile.Entry(profile: clean, token: resolvedToken)
            } else {
                file.hosts.append(KoreLocalHostsFile.Entry(profile: clean, token: resolvedToken))
            }
            try saveLocalFileLocked(file, to: fileURL)
            return clean
        }
    }

    public func remove(id: String) throws {
        lock.lock(); defer { lock.unlock() }
        switch backend {
        case let .defaultsAndKeychain(defaults, storageKey, keychain):
            var all = loadDefaultsProfilesLocked(defaults: defaults, storageKey: storageKey)
            guard let idx = all.firstIndex(where: { $0.id == id }) else {
                throw KoreHostStoreError.hostNotFound(id)
            }
            all.remove(at: idx)
            saveDefaultsProfilesLocked(all, defaults: defaults, storageKey: storageKey)
            try keychain.deleteToken(forHostID: id)

        case let .localFile(fileURL, _, _, _):
            var file = loadLocalFileLocked(at: fileURL)
            guard let idx = file.hosts.firstIndex(where: { $0.profile.id == id }) else {
                throw KoreHostStoreError.hostNotFound(id)
            }
            let removed = file.hosts.remove(at: idx)
            if !file.importedCLIHostIDs.contains(removed.profile.id) {
                file.importedCLIHostIDs.append(removed.profile.id)
            }
            try saveLocalFileLocked(file, to: fileURL)
        }
    }

    public func setDefault(id: String) throws {
        lock.lock(); defer { lock.unlock() }
        let now = Date()
        switch backend {
        case let .defaultsAndKeychain(defaults, storageKey, _):
            var all = loadDefaultsProfilesLocked(defaults: defaults, storageKey: storageKey)
            guard all.contains(where: { $0.id == id }) else {
                throw KoreHostStoreError.hostNotFound(id)
            }
            for idx in all.indices {
                all[idx].isDefault = (all[idx].id == id)
                if all[idx].id == id { all[idx].updatedAt = now }
            }
            saveDefaultsProfilesLocked(all, defaults: defaults, storageKey: storageKey)

        case let .localFile(fileURL, _, _, _):
            var file = loadLocalFileLocked(at: fileURL)
            guard file.hosts.contains(where: { $0.profile.id == id }) else {
                throw KoreHostStoreError.hostNotFound(id)
            }
            for idx in file.hosts.indices {
                file.hosts[idx].profile.isDefault = (file.hosts[idx].profile.id == id)
                if file.hosts[idx].profile.id == id { file.hosts[idx].profile.updatedAt = now }
            }
            try saveLocalFileLocked(file, to: fileURL)
        }
    }

    public func markConnected(id: String, at date: Date = Date()) throws {
        lock.lock(); defer { lock.unlock() }
        switch backend {
        case let .defaultsAndKeychain(defaults, storageKey, _):
            var all = loadDefaultsProfilesLocked(defaults: defaults, storageKey: storageKey)
            guard let idx = all.firstIndex(where: { $0.id == id }) else {
                throw KoreHostStoreError.hostNotFound(id)
            }
            all[idx].lastConnectedAt = date
            all[idx].updatedAt = date
            saveDefaultsProfilesLocked(all, defaults: defaults, storageKey: storageKey)

        case let .localFile(fileURL, _, _, _):
            var file = loadLocalFileLocked(at: fileURL)
            guard let idx = file.hosts.firstIndex(where: { $0.profile.id == id }) else {
                throw KoreHostStoreError.hostNotFound(id)
            }
            file.hosts[idx].profile.lastConnectedAt = date
            file.hosts[idx].profile.updatedAt = date
            try saveLocalFileLocked(file, to: fileURL)
        }
    }

    public func token(forHostID id: String) throws -> String? {
        lock.lock(); defer { lock.unlock() }
        switch backend {
        case let .defaultsAndKeychain(_, _, keychain):
            return try keychain.loadToken(forHostID: id)
        case let .localFile(fileURL, _, _, _):
            return loadLocalFileLocked(at: fileURL).hosts.first(where: { $0.profile.id == id })?.token
        }
    }

    // MARK: - Persistence & Migration Helpers

    private func loadProfilesLocked() -> [KoreHostProfile] {
        switch backend {
        case let .defaultsAndKeychain(defaults, storageKey, _):
            return loadDefaultsProfilesLocked(defaults: defaults, storageKey: storageKey)
        case let .localFile(fileURL, _, _, _):
            return loadLocalFileLocked(at: fileURL).hosts.map(\.profile)
        }
    }

    private func loadDefaultsProfilesLocked(defaults: UserDefaults, storageKey: String) -> [KoreHostProfile] {
        guard let data = defaults.data(forKey: storageKey) else { return [] }
        if let decoded = try? legacyDecoder.decode([KoreHostProfile].self, from: data) {
            return decoded
        }
        if let decoded = try? decoder.decode([KoreHostProfile].self, from: data) {
            return decoded
        }
        return []
    }

    private func saveDefaultsProfilesLocked(_ profiles: [KoreHostProfile], defaults: UserDefaults, storageKey: String) {
        let plainEncoder = JSONEncoder()
        guard let data = try? plainEncoder.encode(profiles) else { return }
        defaults.set(data, forKey: storageKey)
    }

    private func loadLocalFileLocked(at url: URL) -> KoreLocalHostsFile {
        guard let data = try? Data(contentsOf: url) else {
            return KoreLocalHostsFile()
        }
        if let decoded = try? decoder.decode(KoreLocalHostsFile.self, from: data) {
            return decoded
        }
        if let decoded = try? legacyDecoder.decode(KoreLocalHostsFile.self, from: data) {
            return decoded
        }
        return KoreLocalHostsFile()
    }

    private func saveLocalFileLocked(_ file: KoreLocalHostsFile, to url: URL) throws {
        let data = try encoder.encode(file)
        try KorePrivateFileIO.writePrivateFile(data, to: url)
    }

    /// Migrates legacy `UserDefaults` profiles and Kore CLI `~/.config/kore/hosts.json`
    /// entries into the `0600` local hosts file WITHOUT ever calling macOS Keychain.
    private func migrateIntoLocalFileLockedIfNeeded() {
        guard case let .localFile(fileURL, cliHostsURL, legacyDefaults, legacyStorageKey) = backend else {
            return
        }
        let fileExists = FileManager.default.fileExists(atPath: fileURL.path)
        var local = loadLocalFileLocked(at: fileURL)
        var dirty = false

        // 1. Migrate legacy UserDefaults host profiles (metadata only; never touches Keychain).
        if !local.migratedLegacyDefaults, let legacyDefaults {
            let legacyProfiles = loadDefaultsProfilesLocked(defaults: legacyDefaults, storageKey: legacyStorageKey)
            for profile in legacyProfiles {
                let exists = local.hosts.contains {
                    $0.profile.id == profile.id || $0.profile.label.caseInsensitiveCompare(profile.label) == .orderedSame
                }
                if !exists {
                    local.hosts.append(KoreLocalHostsFile.Entry(profile: profile, token: nil))
                    dirty = true
                }
            }
            if !legacyProfiles.isEmpty || fileExists {
                local.migratedLegacyDefaults = true
                dirty = true
            }
        }

        // 2. Import / hydrate profiles and tokens from Kore CLI (`~/.config/kore/hosts.json`).
        if let cliHostsURL,
           let cliData = try? Data(contentsOf: cliHostsURL),
           let cliFile = try? JSONDecoder().decode(KoreCLIHostsFile.self, from: cliData),
           let cliHosts = cliFile.hosts {
            let isoFormatter = ISO8601DateFormatter()
            for entry in cliHosts {
                var endpoints = (entry.endpoints ?? []).map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
                if endpoints.isEmpty, let url = entry.url?.trimmingCharacters(in: .whitespacesAndNewlines), !url.isEmpty {
                    endpoints = [url]
                }
                guard !endpoints.isEmpty else { continue }

                // Normalize valid endpoints.
                let normalized: [String] = endpoints.compactMap { raw in
                    guard let spec = try? KoreEndpointSpec.parseOrHostPort(raw) else { return nil }
                    if case .http(let h) = spec { return h.baseURLString }
                    return spec.uriString
                }
                guard let primary = normalized.first else { continue }

                let cliID = (entry.id?.trimmingCharacters(in: .whitespacesAndNewlines)).flatMap { $0.isEmpty ? nil : $0 }
                    ?? "host:cli:\(KorePrivateFileIO.sanitizeFilenameComponent(primary))"
                let cliToken = entry.token?.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty

                // If a profile with matching ID or endpoint already exists locally (e.g. migrated from
                // legacy UserDefaults without a token because we skip Keychain), hydrate its token!
                if let matchIdx = local.hosts.firstIndex(where: { existing in
                    existing.profile.id == cliID || KoreHostDirectory.sameEndpoint(existing.profile, primary)
                }) {
                    if local.hosts[matchIdx].token == nil, let cliToken {
                        local.hosts[matchIdx].token = cliToken
                        dirty = true
                    }
                    if !local.importedCLIHostIDs.contains(cliID) {
                        local.importedCLIHostIDs.append(cliID)
                        dirty = true
                    }
                    continue
                }

                // Do not resurrect a CLI host that the user previously imported and explicitly removed.
                if local.importedCLIHostIDs.contains(cliID) {
                    continue
                }

                let rawName = (entry.alias ?? entry.label ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                let suggested = rawName.isEmpty
                    ? (URL(string: primary)?.host ?? "Kore Host")
                    : rawName
                let uniqueLabel = KoreHostDirectory.uniqueLabel(suggested, existing: local.hosts.map(\.profile))
                let updatedAt = entry.updatedAt.flatMap { isoFormatter.date(from: $0) } ?? Date()
                let hasDefaultAlready = local.hosts.contains(where: { $0.profile.isDefault })
                let isDefault = (entry.isDefault == true) && !hasDefaultAlready
                let preferred = (try? KoreEndpointSpec.parseOrHostPort(primary))?.transportKind

                let profile = KoreHostProfile(
                    id: cliID,
                    label: uniqueLabel,
                    endpoints: normalized,
                    tlsFingerprint: entry.tlsFingerprint?.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty,
                    hostID: entry.hostID?.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty,
                    preferredTransport: preferred,
                    isDefault: isDefault,
                    lastConnectedAt: nil,
                    createdAt: updatedAt,
                    updatedAt: updatedAt
                )
                local.hosts.append(KoreLocalHostsFile.Entry(profile: profile, token: cliToken))
                local.importedCLIHostIDs.append(cliID)
                dirty = true
            }
        }

        if dirty {
            try? saveLocalFileLocked(local, to: fileURL)
        } else if fileExists {
            // Ensure permissions are strictly 0600 even if modified externally.
            _ = chmod(fileURL.path, 0o600)
        }
    }
}

private extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}
