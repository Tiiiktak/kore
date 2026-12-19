import Foundation

/// Decides, for a hardware key press on iOS (`UIPress.key`), whether the
/// terminal encodes it itself or leaves it to UIKit's text system, which
/// runs input methods and dead keys and then calls `insertText` or
/// `setMarkedText`. Kept free of UIKit so it can be tested on macOS.
public enum KoreHardwareKeyRouting {
    public enum Route: Equatable, Sendable {
        /// Encode this key and send it; do not pass the press on.
        case encode(KoreKeyEvent)
        /// Pass the press on to UIKit (`super.pressesBegan`).
        case textSystem
    }

    /// Input-mode languages whose keyboards compose through marked text.
    public static func isComposingLanguage(_ language: String?) -> Bool {
        guard let language = language?.lowercased() else { return false }
        return ["zh", "ja", "ko", "yue", "vi"].contains { language == $0 || language.hasPrefix($0 + "-") }
    }

    /// - Parameters:
    ///   - key: the physical key (`UIKey.keyCode` through `KorePhysicalKey(hidUsage:)`).
    ///   - modifiers: held modifiers. iOS does not say which side, so
    ///     any Option-as-Alt setting other than off applies to both.
    ///   - characters: `UIKey.characters`, what the layout types.
    ///   - charactersIgnoringModifiers: `UIKey.charactersIgnoringModifiers`.
    ///   - composing: the view has marked text.
    ///   - inputLanguage: `textInputMode?.primaryLanguage`.
    public static func route(action: KoreKeyAction = .press, key: KorePhysicalKey, modifiers: KoreKeyModifiers,
                             characters: String, charactersIgnoringModifiers: String,
                             composing: Bool, inputLanguage: String?, optionAsAlt: KoreOptionAsAlt) -> Route {
        // Command shortcuts belong to the app (paste, key commands);
        // an input method owns every key while it composes.
        if modifiers.contains(.command) || composing { return .textSystem }
        guard key != .unidentified else { return .textSystem }
        let alt = optionAsAlt != .none && optionAsAlt != .automatic && modifiers.contains(.option)
        var mods = modifiers
        if alt { mods.remove(.rightOption) }
        let text = printable(characters)
        let unshifted = printable(charactersIgnoringModifiers).unicodeScalars.first.map { $0.value }

        if key.isModifier || isFunctional(key) {
            return .encode(KoreKeyEvent(action: action, key: key, modifiers: mods, unshiftedCodepoint: unshifted ?? 0))
        }
        if modifiers.contains(.control) || alt {
            // The encoder works from the physical key and the unmodified
            // character; Option-as-Alt must not see the composed one. UIKit's
            // charactersIgnoringModifiers ignores Shift too, so Shift is not
            // consumed, and a letter is uppercased here: Option-Shift-A is
            // ESC A. (A shifted digit or symbol cannot be derived without the
            // layout, so Option-Shift-1 sends ESC 1.)
            var base = alt ? printable(charactersIgnoringModifiers) : text
            if alt, modifiers.contains(.shift), base.unicodeScalars.count == 1,
               base.unicodeScalars.first?.properties.isLowercase == true {
                base = base.uppercased()
            }
            return .encode(KoreKeyEvent(action: action, key: key, modifiers: mods,
                                        consumedModifiers: alt ? [] : mods.intersection(.shift), text: base,
                                        unshiftedCodepoint: unshifted))
        }
        // Plain typing: an input method or a dead key (no characters yet)
        // needs the text system; otherwise encode, so kitty modes see it.
        if isComposingLanguage(inputLanguage) || text.isEmpty { return .textSystem }
        return .encode(KoreKeyEvent(action: action, key: key, modifiers: mods,
                                    consumedModifiers: mods.intersection([.shift, .option]), text: text,
                                    unshiftedCodepoint: unshifted))
    }

    /// Keys with no text of their own.
    public static func isFunctional(_ key: KorePhysicalKey) -> Bool {
        if key.usCharacter != nil { return false }
        switch key {
        case .intlBackslash, .intlRo, .intlYen:
            return false
        case .numpad0, .numpad1, .numpad2, .numpad3, .numpad4, .numpad5, .numpad6, .numpad7, .numpad8, .numpad9,
             .numpadAdd, .numpadSubtract, .numpadMultiply, .numpadDivide, .numpadDecimal, .numpadComma, .numpadEqual:
            return false
        default:
            return true
        }
    }

    /// UIKit names special keys with strings such as `UIKeyInputUpArrow`;
    /// those and control characters are not text.
    static func printable(_ characters: String) -> String {
        if characters.hasPrefix("UIKeyInput") { return "" }
        return KoreKeyEvent.typedText(characters)
    }
}
