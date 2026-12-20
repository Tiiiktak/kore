import Foundation
import KoreDesign
import SwiftUI

/// Main Shell localization helper backed by `zh-Hans.lproj/Shell.strings` and
/// `en.lproj/Shell.strings` via `KoreLocalizationStore.shared`.
///
/// - `@MainActor tr(...)` reads `@Observable KoreLocalizationStore.shared.resolvedLanguageCode`,
///   so every SwiftUI view calling `ShellL10n.tr(...)` refreshes instantaneously on language switch.
/// - `nonisolated trSync(...)` resolves from `UserDefaults("kore.app.language")` + `Bundle.main`
///   for non-isolated error descriptions and background actor helpers.
enum ShellL10n {
    @MainActor
    static var activeLanguageCode: String {
        KoreLocalizationStore.shared.resolvedLanguageCode
    }

    /// Returns the localized string from `Shell.strings` for `key` (MainActor, `@Observable`-tracked).
    @MainActor
    static func tr(_ key: String) -> String {
        KoreLocalizationStore.shared.localizedWithArgs(
            key,
            table: "Shell",
            bundle: .main
        )
    }

    /// Returns a formatted localized string from `Shell.strings` for `key` (MainActor, `@Observable`-tracked).
    @MainActor
    static func tr(_ key: String, _ args: CVarArg...) -> String {
        KoreLocalizationStore.shared.localizedWithArgs(
            key,
            table: "Shell",
            bundle: .main,
            arguments: args
        )
    }

    /// Thread-safe / `nonisolated` lookup for `LocalizedError.errorDescription` and actors.
    nonisolated static func trSync(_ key: String, _ args: CVarArg...) -> String {
        let raw = UserDefaults.standard.string(forKey: KoreLocalizationStore.defaultsKey) ?? "system"
        let code = (KoreAppLanguage(rawValue: raw) ?? .system).resolvedCode()
        let bundle: Bundle = {
            if let path = Bundle.main.path(forResource: code, ofType: "lproj"),
               let b = Bundle(path: path) {
                return b
            }
            if code != "en",
               let path = Bundle.main.path(forResource: "en", ofType: "lproj"),
               let b = Bundle(path: path) {
                return b
            }
            return .main
        }()
        let missing = "__KORE_SHELL_L10N_MISSING__"
        var value = bundle.localizedString(forKey: key, value: missing, table: "Shell")
        if value == missing, code != "en",
           let path = Bundle.main.path(forResource: "en", ofType: "lproj"),
           let enBundle = Bundle(path: path) {
            value = enBundle.localizedString(forKey: key, value: missing, table: "Shell")
        }
        let template = (value == missing) ? key : value
        guard !args.isEmpty else { return template }
        return String(format: template, locale: Locale(identifier: code), arguments: args)
    }
}
