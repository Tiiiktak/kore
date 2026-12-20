import Foundation
import KoreDesign
import SwiftUI

/// Main Shell localization helper backed by `zh-Hans.lproj/Shell.strings` and
/// `en.lproj/Shell.strings` via `KoreLocalizationStore.shared`.
///
/// Because `KoreLocalizationStore` is `@Observable` and reads `resolvedLanguageCode`
/// inside `localizedWithArgs`, every SwiftUI view calling `ShellL10n.tr(...)`
/// refreshes instantaneously when the user changes language in Settings -> General.
@MainActor
enum ShellL10n {
    static var activeLanguageCode: String {
        KoreLocalizationStore.shared.resolvedLanguageCode
    }

    /// Returns the localized string from `Shell.strings` for `key`.
    static func tr(_ key: String) -> String {
        KoreLocalizationStore.shared.localizedWithArgs(
            key,
            table: "Shell",
            bundle: .main
        )
    }

    /// Returns a formatted localized string from `Shell.strings` for `key`.
    static func tr(_ key: String, _ args: CVarArg...) -> String {
        KoreLocalizationStore.shared.localizedWithArgs(
            key,
            table: "Shell",
            bundle: .main,
            arguments: args
        )
    }
}
