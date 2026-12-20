import Foundation
#if canImport(Security)
import Security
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

    public var errorDescription: String? {
        switch self {
        case .invalidLabel: return "host label must be 1..64 non-control characters"
        case .duplicateLabel(let l): return "a host with label '\(l)' already exists"
        case .missingEndpoints: return "host requires at least one endpoint"
        case .invalidEndpoint(let e): return "invalid host endpoint: \(e)"
        case .invalidFingerprint(let f): return "invalid TLS fingerprint: \(f)"
        case .hostNotFound(let id): return "host not found: \(id)"
        case .keychainFailure(let status): return "keychain error (OSStatus \(status))"
        }
    }
}

/// Thread-safe in-memory Keychain implementation for deterministic unit tests.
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

#if canImport(Security)
/// Production Apple Keychain store for Kore host bearer tokens.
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
#endif

/// Persistent multi-transport host profile metadata (stored in `UserDefaults`;
/// bearer tokens are stored separately in `KoreKeychainStore` and never serialized here).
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

/// Persistent multi-host profile store backed by `UserDefaults` (metadata) and
/// `KoreKeychainStore` (bearer tokens).
public final class KoreHostStore: @unchecked Sendable {
    public static let defaultStorageKey = "com.kore.hosts.profiles.v2"

    private let lock = NSLock()
    private let defaults: UserDefaults
    private let storageKey: String
    private let keychain: any KoreKeychainStore
    private let encoder = JSONEncoder()
    private let decoder = JSONDecoder()

    public init(
        defaults: UserDefaults = .standard,
        storageKey: String = KoreHostStore.defaultStorageKey,
        keychain: any KoreKeychainStore
    ) {
        self.defaults = defaults
        self.storageKey = storageKey
        self.keychain = keychain
    }

    #if canImport(Security)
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
        return loadLocked().sorted { $0.label.localizedCaseInsensitiveCompare($1.label) == .orderedAscending }
    }

    public func host(id: String) -> KoreHostProfile? {
        lock.lock(); defer { lock.unlock() }
        return loadLocked().first { $0.id == id }
    }

    public func host(label: String) -> KoreHostProfile? {
        lock.lock(); defer { lock.unlock() }
        let target = label.trimmingCharacters(in: .whitespacesAndNewlines)
        return loadLocked().first { $0.label.caseInsensitiveCompare(target) == .orderedSame }
    }

    public func defaultHost() -> KoreHostProfile? {
        lock.lock(); defer { lock.unlock() }
        let all = loadLocked()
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
        var all = loadLocked()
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
        saveLocked(all)

        if let token {
            let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty {
                try keychain.deleteToken(forHostID: clean.id)
            } else {
                try keychain.saveToken(trimmed, forHostID: clean.id)
            }
        }
        return clean
    }

    public func remove(id: String) throws {
        lock.lock(); defer { lock.unlock() }
        var all = loadLocked()
        guard let idx = all.firstIndex(where: { $0.id == id }) else {
            throw KoreHostStoreError.hostNotFound(id)
        }
        all.remove(at: idx)
        saveLocked(all)
        try keychain.deleteToken(forHostID: id)
    }

    public func setDefault(id: String) throws {
        lock.lock(); defer { lock.unlock() }
        var all = loadLocked()
        guard all.contains(where: { $0.id == id }) else {
            throw KoreHostStoreError.hostNotFound(id)
        }
        let now = Date()
        for idx in all.indices {
            all[idx].isDefault = (all[idx].id == id)
            if all[idx].id == id { all[idx].updatedAt = now }
        }
        saveLocked(all)
    }

    public func markConnected(id: String, at date: Date = Date()) throws {
        lock.lock(); defer { lock.unlock() }
        var all = loadLocked()
        guard let idx = all.firstIndex(where: { $0.id == id }) else {
            throw KoreHostStoreError.hostNotFound(id)
        }
        all[idx].lastConnectedAt = date
        all[idx].updatedAt = date
        saveLocked(all)
    }

    public func token(forHostID id: String) throws -> String? {
        try keychain.loadToken(forHostID: id)
    }

    private func loadLocked() -> [KoreHostProfile] {
        guard let data = defaults.data(forKey: storageKey),
              let decoded = try? decoder.decode([KoreHostProfile].self, from: data) else {
            return []
        }
        return decoded
    }

    private func saveLocked(_ profiles: [KoreHostProfile]) {
        guard let data = try? encoder.encode(profiles) else { return }
        defaults.set(data, forKey: storageKey)
    }
}
