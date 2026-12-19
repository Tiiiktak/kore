import Combine
import Foundation

/// Per-status notification settings used by the four `notifications.activity.status_*` actions.
public struct KoreActivityStatusValue: Sendable, Equatable, Hashable, Codable {
    public var enabled: Bool
    public var tabs: Bool
    public var notifications: Bool
    public var dockBadge: Bool
    public var sound: Bool
    public var soundName: String

    public init(
        enabled: Bool,
        tabs: Bool? = nil,
        notifications: Bool? = nil,
        dockBadge: Bool? = nil,
        sound: Bool? = nil,
        soundName: String
    ) {
        self.enabled = enabled
        self.tabs = tabs ?? enabled
        self.notifications = notifications ?? enabled
        self.dockBadge = dockBadge ?? enabled
        self.sound = sound ?? enabled
        self.soundName = soundName
    }
}

/// Typed value stored for a setting in `KoreSettingsStore`.
public enum KoreSettingValue: Sendable, Equatable, Hashable, Codable {
    case choice(String)
    case bool(Bool)
    case number(Double)
    case string(String)
    case color(String)
    case activityStatus(KoreActivityStatusValue)
}

/// Errors thrown by `KoreSettingsStore.perform(action:args:)`.
public enum KoreSettingsActionError: Error, Equatable, Sendable {
    case unknownAction(String)
    case missingArgument(action: String, argument: String)
    case invalidValue(action: String, detail: String)
}

/// Platform-neutral, UserDefaults-backed settings store implementing Rex's
/// `client.setting.*` action semantics (Foundation + Combine only).
public final class KoreSettingsStore: ObservableObject {
    public let defaults: UserDefaults
    public let keyPrefix: String
    private let descriptorsByKey: [String: KoreSettingDescriptor]

    @Published public private(set) var values: [String: KoreSettingValue]

    public init(
        defaults: UserDefaults = .standard,
        keyPrefix: String = "kore.setting.",
        descriptors: [KoreSettingDescriptor] = KoreSettingsSchema.all
    ) {
        self.defaults = defaults
        self.keyPrefix = keyPrefix
        self.descriptorsByKey = Dictionary(uniqueKeysWithValues: descriptors.map { ($0.key, $0) })

        var initial: [String: KoreSettingValue] = [:]
        initial.reserveCapacity(descriptors.count)
        for descriptor in descriptors {
            initial[descriptor.key] = Self.loadValue(
                for: descriptor,
                from: defaults,
                storageKey: keyPrefix + descriptor.key
            )
        }
        self.values = initial
    }

    // MARK: - Default & Generic Accessors

    public func descriptor(forKey key: String) -> KoreSettingDescriptor? {
        descriptorsByKey[key]
    }

    public static func defaultValue(for descriptor: KoreSettingDescriptor) -> KoreSettingValue {
        switch descriptor.kind {
        case .choice(_, let defaultValue):
            return .choice(defaultValue)
        case .bool(let defaultValue):
            return .bool(defaultValue)
        case .number(let spec):
            return .number(spec.defaultValue)
        case .string(let defaultValue):
            return .string(defaultValue)
        case .color(let defaultHex):
            return .color(normalizeHexColor(defaultHex) ?? defaultHex)
        case .activityStatus(_, let defaultEnabled, let defaultSoundName):
            return .activityStatus(
                KoreActivityStatusValue(enabled: defaultEnabled, soundName: defaultSoundName)
            )
        }
    }

    public func value(forKey key: String) -> KoreSettingValue? {
        if let existing = values[key] {
            return existing
        }
        guard let descriptor = descriptorsByKey[key] else { return nil }
        return Self.defaultValue(for: descriptor)
    }

    public func setValue(_ newValue: KoreSettingValue, forKey key: String) {
        guard let descriptor = descriptorsByKey[key] else { return }
        let validated = Self.coerce(newValue, for: descriptor)
        values[key] = validated
        Self.saveValue(validated, to: defaults, storageKey: keyPrefix + key)
    }

    public func reset(key: String) {
        guard let descriptor = descriptorsByKey[key] else { return }
        let def = Self.defaultValue(for: descriptor)
        values[key] = def
        defaults.removeObject(forKey: keyPrefix + key)
    }

    public func resetAll() {
        for (key, descriptor) in descriptorsByKey {
            values[key] = Self.defaultValue(for: descriptor)
            defaults.removeObject(forKey: keyPrefix + key)
        }
    }

    public func isModified(key: String) -> Bool {
        guard let descriptor = descriptorsByKey[key], let current = values[key] else {
            return false
        }
        return current != Self.defaultValue(for: descriptor)
    }

    // MARK: - Typed Accessors

    public func bool(forKey key: String) -> Bool {
        if case .bool(let flag) = value(forKey: key) { return flag }
        return false
    }

    public func setBool(_ flag: Bool, forKey key: String) {
        setValue(.bool(flag), forKey: key)
    }

    public func choice(forKey key: String) -> String {
        if case .choice(let selected) = value(forKey: key) { return selected }
        return ""
    }

    public func setChoice(_ selected: String, forKey key: String) {
        setValue(.choice(selected), forKey: key)
    }

    public func number(forKey key: String) -> Double {
        if case .number(let num) = value(forKey: key) { return num }
        return 0
    }

    public func setNumber(_ num: Double, forKey key: String) {
        setValue(.number(num), forKey: key)
    }

    public func string(forKey key: String) -> String {
        if case .string(let text) = value(forKey: key) { return text }
        return ""
    }

    public func setString(_ text: String, forKey key: String) {
        setValue(.string(text), forKey: key)
    }

    public func colorHex(forKey key: String) -> String {
        if case .color(let hex) = value(forKey: key) { return hex }
        return "#007AFF"
    }

    public func setColorHex(_ hex: String, forKey key: String) {
        setValue(.color(hex), forKey: key)
    }

    public func activityStatus(forKey key: String) -> KoreActivityStatusValue {
        if case .activityStatus(let status) = value(forKey: key) { return status }
        return KoreActivityStatusValue(enabled: false, soundName: "attention")
    }

    public func setActivityStatus(_ status: KoreActivityStatusValue, forKey key: String) {
        setValue(.activityStatus(status), forKey: key)
    }

    // MARK: - Rex Action Semantics

    /// Executes a `client.setting.<tab>.<group>.<setting>` action following Rex's schema rules:
    /// - Choice with no `value`: cycles to the next choice and wraps around.
    /// - Bool with no `value`: toggles.
    /// - Number: supports `reset: true`, `value: number` (clamped), `increase: int`, `decrease: int`.
    /// - String / Color: requires `value: string`.
    /// - Activity status: empty args toggles; `value` sets all channels; sub-keys override channels.
    @discardableResult
    public func perform(action: String, args: [String: Any] = [:]) throws -> KoreSettingValue {
        guard action.hasPrefix(KoreSettingsSchema.actionPrefix) else {
            throw KoreSettingsActionError.unknownAction(action)
        }
        let key = String(action.dropFirst(KoreSettingsSchema.actionPrefix.count))
        guard let descriptor = descriptorsByKey[key] else {
            throw KoreSettingsActionError.unknownAction(action)
        }

        switch descriptor.kind {
        case .choice(let allowed, let defaultValue):
            let next: String
            if let raw = args["value"] {
                guard let str = raw as? String, allowed.contains(str) else {
                    throw KoreSettingsActionError.invalidValue(
                        action: action,
                        detail: "Expected one of \(allowed.joined(separator: ", "))"
                    )
                }
                next = str
            } else {
                guard !allowed.isEmpty else {
                    throw KoreSettingsActionError.invalidValue(action: action, detail: "No choices available")
                }
                let current: String
                if case .choice(let cur) = value(forKey: key) {
                    current = cur
                } else {
                    current = defaultValue
                }
                if let idx = allowed.firstIndex(of: current) {
                    next = allowed[(idx + 1) % allowed.count]
                } else {
                    next = allowed[0]
                }
            }
            let result = KoreSettingValue.choice(next)
            setValue(result, forKey: key)
            return result

        case .bool:
            let next: Bool
            if let raw = args["value"] {
                guard let flag = Self.extractBool(raw) else {
                    throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected boolean for 'value'")
                }
                next = flag
            } else {
                next = !bool(forKey: key)
            }
            let result = KoreSettingValue.bool(next)
            setValue(result, forKey: key)
            return result

        case .number(let spec):
            let hasReset = args["reset"] != nil
            let hasValue = args["value"] != nil
            let hasIncrease = args["increase"] != nil
            let hasDecrease = args["decrease"] != nil
            guard hasReset || hasValue || hasIncrease || hasDecrease else {
                throw KoreSettingsActionError.missingArgument(
                    action: action,
                    argument: "value, increase, decrease, or reset"
                )
            }

            if let rawReset = args["reset"] {
                guard let shouldReset = Self.extractBool(rawReset) else {
                    throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected boolean for 'reset'")
                }
                if shouldReset {
                    reset(key: key)
                    return .number(spec.defaultValue)
                }
                if !hasValue && !hasIncrease && !hasDecrease {
                    return .number(number(forKey: key))
                }
            }

            if let rawValue = args["value"] {
                guard let numeric = Self.extractDouble(rawValue) else {
                    throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected number for 'value'")
                }
                let clamped = Self.cleanNumber(spec.clamp(numeric))
                let result = KoreSettingValue.number(clamped)
                setValue(result, forKey: key)
                return result
            }

            var stepDelta = 0
            if let rawInc = args["increase"] {
                guard let inc = Self.extractInt(rawInc), inc >= 0 else {
                    throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected non-negative integer for 'increase'")
                }
                stepDelta += inc
            }
            if let rawDec = args["decrease"] {
                guard let dec = Self.extractInt(rawDec), dec >= 0 else {
                    throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected non-negative integer for 'decrease'")
                }
                stepDelta -= dec
            }

            let updated = Self.cleanNumber(spec.clamp(number(forKey: key) + Double(stepDelta) * spec.step))
            let result = KoreSettingValue.number(updated)
            setValue(result, forKey: key)
            return result

        case .string:
            guard let raw = args["value"] else {
                throw KoreSettingsActionError.missingArgument(action: action, argument: "value")
            }
            guard let text = raw as? String else {
                throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected string for 'value'")
            }
            let result = KoreSettingValue.string(text)
            setValue(result, forKey: key)
            return result

        case .color:
            guard let raw = args["value"] else {
                throw KoreSettingsActionError.missingArgument(action: action, argument: "value")
            }
            guard let text = raw as? String, let normalized = Self.normalizeHexColor(text) else {
                throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected hex color (#RRGGBB)")
            }
            let result = KoreSettingValue.color(normalized)
            setValue(result, forKey: key)
            return result

        case .activityStatus(let soundNames, _, _):
            var current = activityStatus(forKey: key)
            if args.isEmpty {
                let toggled = !current.enabled
                current.enabled = toggled
                current.tabs = toggled
                current.notifications = toggled
                current.dockBadge = toggled
                current.sound = toggled
            } else {
                let explicitMaster: Bool?
                if let rawMaster = args["value"] {
                    guard let master = Self.extractBool(rawMaster) else {
                        throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected boolean for 'value'")
                    }
                    explicitMaster = master
                    current.enabled = master
                    current.tabs = master
                    current.notifications = master
                    current.dockBadge = master
                    current.sound = master
                } else {
                    explicitMaster = nil
                }

                var touchedChannel = false
                if let rawTabs = args["tabs"] {
                    guard let flag = Self.extractBool(rawTabs) else {
                        throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected boolean for 'tabs'")
                    }
                    current.tabs = flag
                    touchedChannel = true
                }
                if let rawNotif = args["notifications"] {
                    guard let flag = Self.extractBool(rawNotif) else {
                        throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected boolean for 'notifications'")
                    }
                    current.notifications = flag
                    touchedChannel = true
                }
                if let rawBadge = args["dock_badge"] {
                    guard let flag = Self.extractBool(rawBadge) else {
                        throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected boolean for 'dock_badge'")
                    }
                    current.dockBadge = flag
                    touchedChannel = true
                }
                if let rawSound = args["sound"] {
                    guard let flag = Self.extractBool(rawSound) else {
                        throw KoreSettingsActionError.invalidValue(action: action, detail: "Expected boolean for 'sound'")
                    }
                    current.sound = flag
                    touchedChannel = true
                }
                if let rawSoundName = args["sound_name"] {
                    guard let name = rawSoundName as? String, soundNames.contains(name) else {
                        throw KoreSettingsActionError.invalidValue(
                            action: action,
                            detail: "Expected one of \(soundNames.joined(separator: ", "))"
                        )
                    }
                    current.soundName = name
                }
                if touchedChannel && explicitMaster == nil {
                    current.enabled = current.tabs || current.notifications || current.dockBadge || current.sound
                }
            }

            let result = KoreSettingValue.activityStatus(current)
            setValue(result, forKey: key)
            return result
        }
    }

    // MARK: - Persistence & Validation Helpers

    private static func loadValue(
        for descriptor: KoreSettingDescriptor,
        from defaults: UserDefaults,
        storageKey: String
    ) -> KoreSettingValue {
        guard let raw = defaults.object(forKey: storageKey) else {
            return defaultValue(for: descriptor)
        }
        switch descriptor.kind {
        case .choice(let allowed, let def):
            if let str = raw as? String, allowed.contains(str) {
                return .choice(str)
            }
            return .choice(def)
        case .bool(let def):
            if let flag = extractBool(raw) {
                return .bool(flag)
            }
            return .bool(def)
        case .number(let spec):
            if let num = extractDouble(raw) {
                return .number(cleanNumber(spec.clamp(num)))
            }
            return .number(spec.defaultValue)
        case .string(let def):
            if let str = raw as? String {
                return .string(str)
            }
            return .string(def)
        case .color(let def):
            if let str = raw as? String, let normalized = normalizeHexColor(str) {
                return .color(normalized)
            }
            return .color(normalizeHexColor(def) ?? def)
        case .activityStatus(let soundNames, let defEnabled, let defSound):
            if let data = raw as? Data,
               var decoded = try? JSONDecoder().decode(KoreActivityStatusValue.self, from: data)
            {
                if !soundNames.contains(decoded.soundName) {
                    decoded.soundName = defSound
                }
                return .activityStatus(decoded)
            }
            return .activityStatus(KoreActivityStatusValue(enabled: defEnabled, soundName: defSound))
        }
    }

    private static func saveValue(
        _ value: KoreSettingValue,
        to defaults: UserDefaults,
        storageKey: String
    ) {
        switch value {
        case .choice(let str):
            defaults.set(str, forKey: storageKey)
        case .bool(let flag):
            defaults.set(flag, forKey: storageKey)
        case .number(let num):
            defaults.set(num, forKey: storageKey)
        case .string(let str):
            defaults.set(str, forKey: storageKey)
        case .color(let hex):
            defaults.set(hex, forKey: storageKey)
        case .activityStatus(let status):
            if let data = try? JSONEncoder().encode(status) {
                defaults.set(data, forKey: storageKey)
            }
        }
    }

    private static func coerce(
        _ value: KoreSettingValue,
        for descriptor: KoreSettingDescriptor
    ) -> KoreSettingValue {
        switch (descriptor.kind, value) {
        case (.choice(let allowed, let def), .choice(let str)):
            return .choice(allowed.contains(str) ? str : def)
        case (.bool, .bool(let flag)):
            return .bool(flag)
        case (.number(let spec), .number(let num)):
            return .number(cleanNumber(spec.clamp(num)))
        case (.string, .string(let str)):
            return .string(str)
        case (.color(let def), .color(let hex)):
            return .color(normalizeHexColor(hex) ?? (normalizeHexColor(def) ?? def))
        case (.activityStatus(let soundNames, _, let defSound), .activityStatus(var status)):
            if !soundNames.contains(status.soundName) {
                status.soundName = defSound
            }
            return .activityStatus(status)
        default:
            return defaultValue(for: descriptor)
        }
    }

    private static func cleanNumber(_ value: Double) -> Double {
        let rounded = (value * 1_000_000).rounded() / 1_000_000
        return rounded == -0.0 ? 0.0 : rounded
    }

    private static func extractBool(_ raw: Any) -> Bool? {
        if let nsNumber = raw as? NSNumber {
            if CFGetTypeID(nsNumber) == CFBooleanGetTypeID() {
                return nsNumber.boolValue
            }
            return nil
        }
        return raw as? Bool
    }

    private static func extractInt(_ raw: Any) -> Int? {
        if let nsNumber = raw as? NSNumber {
            if CFGetTypeID(nsNumber) == CFBooleanGetTypeID() {
                return nil
            }
            let dbl = nsNumber.doubleValue
            guard dbl.isFinite && dbl.rounded() == dbl else { return nil }
            return Int(dbl)
        }
        return raw as? Int
    }

    private static func extractDouble(_ raw: Any) -> Double? {
        if let nsNumber = raw as? NSNumber {
            if CFGetTypeID(nsNumber) == CFBooleanGetTypeID() {
                return nil
            }
            let dbl = nsNumber.doubleValue
            return dbl.isFinite ? dbl : nil
        }
        if let dbl = raw as? Double, dbl.isFinite { return dbl }
        if let flt = raw as? Float, flt.isFinite { return Double(flt) }
        if let int = raw as? Int { return Double(int) }
        return nil
    }

    public static func normalizeHexColor(_ raw: String) -> String? {
        var cleaned = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if cleaned.hasPrefix("#") {
            cleaned.removeFirst()
        }
        guard cleaned.allSatisfy({ $0.isHexDigit }) else { return nil }
        switch cleaned.count {
        case 3:
            let expanded = cleaned.map { "\($0)\($0)" }.joined()
            return "#" + expanded.uppercased()
        case 6, 8:
            return "#" + cleaned.uppercased()
        default:
            return nil
        }
    }
}
