import Foundation
import Observation
import SwiftUI

/// User-selectable app display language persisted in `UserDefaults` (`kore.app.language`).
public enum KoreAppLanguage: String, CaseIterable, Identifiable, Codable, Sendable {
    case system = "system"
    case zhHans = "zh-Hans"
    case en = "en"

    public var id: String { rawValue }

    /// Resolves `.system` against the provided preferred languages list (`Locale.preferredLanguages`).
    public func resolvedCode(preferredLanguages: [String] = Locale.preferredLanguages) -> String {
        switch self {
        case .zhHans:
            return "zh-Hans"
        case .en:
            return "en"
        case .system:
            for code in preferredLanguages {
                let lower = code.lowercased()
                if lower.hasPrefix("zh") {
                    return "zh-Hans"
                }
                if lower.hasPrefix("en") {
                    return "en"
                }
            }
            return "en"
        }
    }

    /// Native display name of the language option itself.
    @MainActor
    public var nativeDisplayName: String {
        switch self {
        case .system: return KoreLocalizationStore.shared.localized("language.system")
        case .zhHans: return "简体中文"
        case .en: return "English"
        }
    }
}

/// Parity report comparing `.strings` keys between `en.lproj` and `zh-Hans.lproj`.
public struct KoreLocalizationParityReport: Equatable, Sendable {
    public let table: String
    public let enKeyCount: Int
    public let zhHansKeyCount: Int
    public let missingInZhHans: [String]
    public let missingInEn: [String]

    public var isComplete: Bool {
        missingInZhHans.isEmpty && missingInEn.isEmpty && enKeyCount > 0
    }
}

/// Live bilingual (`zh-Hans` + `en`) localization engine backed by real `.lproj/<Table>.strings`
/// bundles. Changing `language` updates `effectiveLocale` and `resolvedLanguageCode` on MainActor
/// so every SwiftUI view observing `KoreLocalizationStore.shared` or `@Environment(\.locale)`
/// refreshes instantaneously with zero app restart.
@MainActor
@Observable
public final class KoreLocalizationStore {
    public static let defaultsKey = "kore.app.language"
    public static let shared = KoreLocalizationStore()

    /// The `KoreDesign` SwiftPM resource bundle containing shared `Localizable.strings`.
    public nonisolated static var designResourceBundle: Bundle { Bundle.module }

    @ObservationIgnored
    private let defaults: UserDefaults

    @ObservationIgnored
    private let preferredLanguagesProvider: () -> [String]

    @ObservationIgnored
    private var cachedLprojBundles: [String: Bundle] = [:]

    /// Persisted language preference (`system`, `zh-Hans`, `en`).
    public var language: KoreAppLanguage {
        didSet {
            guard language != oldValue else { return }
            defaults.set(language.rawValue, forKey: Self.defaultsKey)
            recomputeResolvedState()
        }
    }

    /// Resolved canonical language code (`"zh-Hans"` or `"en"`).
    public private(set) var resolvedLanguageCode: String

    /// Effective `Locale` to inject at root scenes via `.environment(\.locale, store.effectiveLocale)`.
    public private(set) var effectiveLocale: Locale

    public init(
        defaults: UserDefaults = .standard,
        preferredLanguagesProvider: @escaping () -> [String] = { Locale.preferredLanguages }
    ) {
        self.defaults = defaults
        self.preferredLanguagesProvider = preferredLanguagesProvider
        let raw = defaults.string(forKey: Self.defaultsKey)
        let initial = raw.flatMap(KoreAppLanguage.init(rawValue:)) ?? .system
        let code = initial.resolvedCode(preferredLanguages: preferredLanguagesProvider())
        self.language = initial
        self.resolvedLanguageCode = code
        self.effectiveLocale = Locale(identifier: code)
    }

    /// Re-evaluates `.system` language resolution (e.g., if macOS/iOS system language changed).
    public func refreshSystemLanguage() {
        recomputeResolvedState()
    }

    private func recomputeResolvedState() {
        let code = language.resolvedCode(preferredLanguages: preferredLanguagesProvider())
        if resolvedLanguageCode != code {
            resolvedLanguageCode = code
        }
        let nextLocale = Locale(identifier: code)
        if effectiveLocale.identifier != nextLocale.identifier {
            effectiveLocale = nextLocale
        }
    }

    /// Looks up `key` in `<resolvedLanguageCode>.lproj/<table>.strings`, searching
    /// `bundle` (if provided), `Bundle.main`, and `KoreDesign`'s `Bundle.module`.
    ///
    /// Because this method reads `resolvedLanguageCode`, any SwiftUI `View.body` calling
    /// `KoreLocalizationStore.shared.localized(...)` automatically subscribes via
    /// Swift Observation and re-renders immediately when `language` changes.
    public func localized(
        _ key: String,
        table: String = "Localizable",
        bundle: Bundle? = nil,
        defaultValue: String? = nil,
        _ args: CVarArg...
    ) -> String {
        localizedWithArgs(key, table: table, bundle: bundle, defaultValue: defaultValue, arguments: args)
    }

    /// Array-argument variant convenient for wrapper helpers (`ShellL10n.tr`, `SettingsL10n.tr`).
    public func localizedWithArgs(
        _ key: String,
        table: String = "Localizable",
        bundle: Bundle? = nil,
        defaultValue: String? = nil,
        arguments: [CVarArg] = []
    ) -> String {
        let code = resolvedLanguageCode
        let template = resolveTemplate(key: key, table: table, languageCode: code, preferredBundle: bundle)
            ?? defaultValue
            ?? key
        guard !arguments.isEmpty else { return template }
        return String(format: template, locale: effectiveLocale, arguments: arguments)
    }

    private func resolveTemplate(
        key: String,
        table: String,
        languageCode: String,
        preferredBundle: Bundle?
    ) -> String? {
        let sentinel = "__KORE_MISSING_L10N_KEY__"
        var searchBundles: [Bundle] = []
        if let preferredBundle { searchBundles.append(preferredBundle) }
        if Bundle.main != preferredBundle { searchBundles.append(Bundle.main) }
        let designBundle = Self.designResourceBundle
        if designBundle != preferredBundle && designBundle != Bundle.main {
            searchBundles.append(designBundle)
        }

        // First try the active language's .lproj across candidate bundles.
        for base in searchBundles {
            if let lproj = lprojBundle(in: base, languageCode: languageCode) {
                let value = lproj.localizedString(forKey: key, value: sentinel, table: table)
                if value != sentinel {
                    return value
                }
            }
        }
        // Fallback to English .lproj so no raw key leaks if a key is temporarily untranslated.
        if languageCode != "en" {
            for base in searchBundles {
                if let lproj = lprojBundle(in: base, languageCode: "en") {
                    let value = lproj.localizedString(forKey: key, value: sentinel, table: table)
                    if value != sentinel {
                        return value
                    }
                }
            }
        }
        return nil
    }

    private func lprojBundle(in base: Bundle, languageCode: String) -> Bundle? {
        let cacheKey = "\(base.bundlePath)::\(languageCode)"
        if let cached = cachedLprojBundles[cacheKey] {
            return cached
        }
        let candidates = languageCode == "zh-Hans"
            ? ["zh-Hans", "zh_CN", "zh"]
            : [languageCode]
        for candidate in candidates {
            if let path = base.path(forResource: candidate, ofType: "lproj"),
               let bundle = Bundle(path: path) {
                cachedLprojBundles[cacheKey] = bundle
                return bundle
            }
        }
        return nil
    }

    // MARK: - Key Parity Verification (for Unit Tests & CI)

    /// Loads all keys from `<languageCode>.lproj/<table>.strings` inside `bundle`.
    public nonisolated static func stringsKeys(
        table: String = "Localizable",
        languageCode: String,
        in bundle: Bundle? = nil
    ) -> Set<String> {
        let resolvedBundle = bundle ?? Bundle.module
        guard let lprojPath = resolvedBundle.path(forResource: languageCode, ofType: "lproj"),
              let lproj = Bundle(path: lprojPath),
              let stringsURL = lproj.url(forResource: table, withExtension: "strings"),
              let dict = NSDictionary(contentsOf: stringsURL) as? [String: String] else {
            return []
        }
        return Set(dict.keys)
    }

    /// Compares `en.lproj/<table>.strings` and `zh-Hans.lproj/<table>.strings` in `bundle`.
    public nonisolated static func checkKeyParity(
        table: String = "Localizable",
        in bundle: Bundle? = nil
    ) -> KoreLocalizationParityReport {
        let resolvedBundle = bundle ?? Bundle.module
        let enKeys = stringsKeys(table: table, languageCode: "en", in: resolvedBundle)
        let zhKeys = stringsKeys(table: table, languageCode: "zh-Hans", in: resolvedBundle)
        return KoreLocalizationParityReport(
            table: table,
            enKeyCount: enKeys.count,
            zhHansKeyCount: zhKeys.count,
            missingInZhHans: enKeys.subtracting(zhKeys).sorted(),
            missingInEn: zhKeys.subtracting(enKeys).sorted()
        )
    }
}

/// Concise helper for shared `Localizable.strings` lookups.
@MainActor
public enum KoreL10n {
    public static func tr(_ key: String, table: String = "Localizable", _ args: CVarArg...) -> String {
        KoreLocalizationStore.shared.localizedWithArgs(key, table: table, arguments: args)
    }
}
