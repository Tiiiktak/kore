import Foundation

/// Press, release or auto-repeat, as in `GhosttyKeyAction`.
public enum KoreKeyAction: Sendable {
    case press, release, `repeat`
}

/// Keyboard modifiers, with the right-hand side bits Ghostty uses to tell
/// left and right Option apart (`macos-option-as-alt = left/right`).
/// The bit layout matches `GhosttyMods`.
public struct KoreKeyModifiers: OptionSet, Hashable, Sendable {
    public let rawValue: UInt16

    public init(rawValue: UInt16) {
        self.rawValue = rawValue
    }

    public static let shift = KoreKeyModifiers(rawValue: 1 << 0)
    public static let control = KoreKeyModifiers(rawValue: 1 << 1)
    public static let option = KoreKeyModifiers(rawValue: 1 << 2)
    public static let command = KoreKeyModifiers(rawValue: 1 << 3)
    public static let capsLock = KoreKeyModifiers(rawValue: 1 << 4)
    public static let numLock = KoreKeyModifiers(rawValue: 1 << 5)
    public static let rightShift = KoreKeyModifiers(rawValue: 1 << 6)
    public static let rightControl = KoreKeyModifiers(rawValue: 1 << 7)
    public static let rightOption = KoreKeyModifiers(rawValue: 1 << 8)
    public static let rightCommand = KoreKeyModifiers(rawValue: 1 << 9)

    /// Shift, Control, Option and Command without lock or side bits.
    public var core: KoreKeyModifiers { intersection([.shift, .control, .option, .command]) }
}

/// Ghostty's `macos-option-as-alt` and Rex's Option Key Behavior
/// (`Workspace.terminalOptionKeyBehavior`): which Option keys act as Alt
/// (Meta), sending ESC-prefixed or modifier-encoded keys instead of the
/// character the layout composes (`å` for Option-a on a US layout).
public enum KoreOptionAsAlt: String, CaseIterable, Sendable {
    /// Rex's default, "Automatic (by keyboard layout)", which is also
    /// Ghostty's unset default: Alt on the U.S. and U.S. International
    /// layouts, composing characters on every other layout. Resolve it
    /// with `resolved(keyboardLayoutID:)` before encoding.
    case automatic
    case none = "false"
    case both = "true"
    case left
    case right

    /// UserDefaults key read by the apps (`defaults write ... KoreOptionAsAlt true`,
    /// or launch with `-KoreOptionAsAlt left`).
    public static let defaultsKey = "KoreOptionAsAlt"

    /// Layouts where `automatic` means Alt (Rex and Ghostty's list).
    public static let altLayouts: Set<String> = ["com.apple.keylayout.US", "com.apple.keylayout.USInternational"]

    /// Maps Rex's `terminal.keyboard.option` setting choice value to `KoreOptionAsAlt`.
    public static func fromSetting(_ raw: String) -> KoreOptionAsAlt {
        switch raw.lowercased() {
        case "composes_characters", "false", "no", "0", "none": return .none
        case "sends_alt", "true", "yes", "1", "both": return .both
        case "left_sends_alt", "left": return .left
        case "right_sends_alt", "right": return .right
        default: return .automatic
        }
    }

    /// Optional hook set by the app shell to read `KoreSettingsStore`'s
    /// `terminal.keyboard.option` value live. When set and returning a value,
    /// `effective(_:)` uses it (unless an explicit defaults override is present).
    private static let providerLock = NSLock()
    nonisolated(unsafe) private static var _settingProvider: (@Sendable () -> KoreOptionAsAlt?)?

    public static func setSettingProvider(_ provider: (@Sendable () -> KoreOptionAsAlt?)?) {
        providerLock.lock()
        _settingProvider = provider
        providerLock.unlock()
    }

    private static func providedSetting() -> KoreOptionAsAlt? {
        providerLock.lock()
        let provider = _settingProvider
        providerLock.unlock()
        return provider?()
    }

    /// The stored setting; `automatic` when unset or unknown, as in Rex.
    public static func current(_ defaults: UserDefaults = .standard) -> KoreOptionAsAlt {
        if let raw = defaults.string(forKey: defaultsKey) {
            return fromSetting(raw)
        }
        return providedSetting() ?? .automatic
    }

    /// The setting with `automatic` decided by the keyboard layout (a
    /// `TISInputSource` ID such as `com.apple.keylayout.US`; nil when
    /// unknown, which composes).
    public func resolved(keyboardLayoutID: String?) -> KoreOptionAsAlt {
        guard self == .automatic else { return self }
        return keyboardLayoutID.map { Self.altLayouts.contains($0) } == true ? .both : .none
    }

    /// The stored setting resolved for the current keyboard layout on
    /// macOS. iOS reports no layout, so `automatic` composes there, and
    /// UIKit does not say which Option key is held, so `left` and `right`
    /// mean either Option key (`forSidelessModifiers`).
    public static func effective(_ defaults: UserDefaults = .standard) -> KoreOptionAsAlt {
        #if os(macOS)
        return current(defaults).resolved(keyboardLayoutID: KoreMacKeyInput.currentKeyboardLayoutID())
        #else
        return current(defaults).resolved(keyboardLayoutID: nil).forSidelessModifiers
        #endif
    }

    /// For platforms that report no modifier side: `left` and `right`
    /// become `both`, since the encoder could never see a right Option.
    public var forSidelessModifiers: KoreOptionAsAlt {
        self == .left || self == .right ? .both : self
    }

    /// Whether Option, as held in `modifiers`, acts as Alt. `automatic`
    /// must be resolved first; unresolved it composes.
    public func treatsOptionAsAlt(_ modifiers: KoreKeyModifiers) -> Bool {
        guard modifiers.contains(.option) else { return false }
        switch self {
        case .none, .automatic: return false
        case .both: return true
        case .left: return !modifiers.contains(.rightOption)
        case .right: return modifiers.contains(.rightOption)
        }
    }
}

/// Kitty keyboard protocol flags (`CSI > flags u`), as `GhosttyKittyKeyFlags`.
public struct KoreKittyKeyFlags: OptionSet, Hashable, Sendable {
    public let rawValue: UInt8

    public init(rawValue: UInt8) {
        self.rawValue = rawValue
    }

    public static let disambiguate = KoreKittyKeyFlags(rawValue: 1 << 0)
    public static let reportEvents = KoreKittyKeyFlags(rawValue: 1 << 1)
    public static let reportAlternates = KoreKittyKeyFlags(rawValue: 1 << 2)
    public static let reportAll = KoreKittyKeyFlags(rawValue: 1 << 3)
    public static let reportAssociated = KoreKittyKeyFlags(rawValue: 1 << 4)
}

/// Physical (layout-independent) keys, named after the W3C UI Events
/// `KeyboardEvent.code` values. Raw values equal `GhosttyKey`, so a key
/// converts to libghostty with a cast.
public enum KorePhysicalKey: Int, CaseIterable, Sendable {
    case unidentified = 0
    case backquote = 1, backslash, bracketLeft, bracketRight, comma
    case digit0 = 6, digit1, digit2, digit3, digit4, digit5, digit6, digit7, digit8, digit9
    case equal = 16, intlBackslash, intlRo, intlYen
    case a = 20, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p, q, r, s, t, u, v, w, x, y, z
    case minus = 46, period, quote, semicolon, slash
    case altLeft = 51, altRight, backspace, capsLock, contextMenu, controlLeft, controlRight, enter
    case metaLeft = 59, metaRight, shiftLeft, shiftRight, space, tab, convert, kanaMode, nonConvert
    case delete = 68, end, help, home, insert, pageDown, pageUp
    case arrowDown = 75, arrowLeft, arrowRight, arrowUp
    case numLock = 79
    case numpad0 = 80, numpad1, numpad2, numpad3, numpad4, numpad5, numpad6, numpad7, numpad8, numpad9
    case numpadAdd = 90, numpadBackspace, numpadClear, numpadClearEntry, numpadComma, numpadDecimal
    case numpadDivide = 96, numpadEnter, numpadEqual
    case numpadMultiply = 104, numpadParenLeft, numpadParenRight, numpadSubtract, numpadSeparator
    case escape = 120
    case f1 = 121, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12
    case f13 = 133, f14, f15, f16, f17, f18, f19, f20, f21, f22, f23, f24, f25
    case fn = 146, fnLock, printScreen, scrollLock, pause
    case audioVolumeDown = 169, audioVolumeMute, audioVolumeUp

    /// Whether this is a modifier key itself (Shift, Control, ...).
    public var isModifier: Bool {
        switch self {
        case .shiftLeft, .shiftRight, .controlLeft, .controlRight, .altLeft, .altRight,
             .metaLeft, .metaRight, .capsLock, .fn:
            return true
        default:
            return false
        }
    }

    /// The key for a macOS virtual key code (`NSEvent.keyCode`, the
    /// `kVK_*` constants), following Ghostty's `keycodes.zig` table.
    public init?(macKeyCode code: UInt16) {
        guard let key = Self.macTable[code] else { return nil }
        self = key
    }

    /// The key for a USB HID usage on the keyboard page (iOS
    /// `UIKey.keyCode`, `UIKeyboardHIDUsage`).
    public init?(hidUsage usage: Int) {
        guard let key = Self.hidTable[usage] else { return nil }
        self = key
    }

    private static let macTable: [UInt16: KorePhysicalKey] = [
        0x00: .a, 0x01: .s, 0x02: .d, 0x03: .f, 0x04: .h, 0x05: .g, 0x06: .z, 0x07: .x,
        0x08: .c, 0x09: .v, 0x0A: .intlBackslash, 0x0B: .b, 0x0C: .q, 0x0D: .w, 0x0E: .e, 0x0F: .r,
        0x10: .y, 0x11: .t, 0x12: .digit1, 0x13: .digit2, 0x14: .digit3, 0x15: .digit4, 0x16: .digit6,
        0x17: .digit5, 0x18: .equal, 0x19: .digit9, 0x1A: .digit7, 0x1B: .minus, 0x1C: .digit8,
        0x1D: .digit0, 0x1E: .bracketRight, 0x1F: .o, 0x20: .u, 0x21: .bracketLeft, 0x22: .i,
        0x23: .p, 0x24: .enter, 0x25: .l, 0x26: .j, 0x27: .quote, 0x28: .k, 0x29: .semicolon,
        0x2A: .backslash, 0x2B: .comma, 0x2C: .slash, 0x2D: .n, 0x2E: .m, 0x2F: .period,
        0x30: .tab, 0x31: .space, 0x32: .backquote, 0x33: .backspace, 0x35: .escape,
        0x36: .metaRight, 0x37: .metaLeft, 0x38: .shiftLeft, 0x39: .capsLock, 0x3A: .altLeft,
        0x3B: .controlLeft, 0x3C: .shiftRight, 0x3D: .altRight, 0x3E: .controlRight, 0x3F: .fn,
        0x40: .f17, 0x41: .numpadDecimal, 0x43: .numpadMultiply, 0x45: .numpadAdd, 0x47: .numLock,
        0x48: .audioVolumeUp, 0x49: .audioVolumeDown, 0x4A: .audioVolumeMute, 0x4B: .numpadDivide,
        0x4C: .numpadEnter, 0x4E: .numpadSubtract, 0x4F: .f18, 0x50: .f19, 0x51: .numpadEqual,
        0x52: .numpad0, 0x53: .numpad1, 0x54: .numpad2, 0x55: .numpad3, 0x56: .numpad4,
        0x57: .numpad5, 0x58: .numpad6, 0x59: .numpad7, 0x5A: .f20, 0x5B: .numpad8, 0x5C: .numpad9,
        0x5D: .intlYen, 0x5E: .intlRo, 0x5F: .numpadComma, 0x60: .f5, 0x61: .f6, 0x62: .f7,
        0x63: .f3, 0x64: .f8, 0x65: .f9, 0x67: .f11,
        0x69: .f13, 0x6A: .f16, 0x6B: .f14, 0x6D: .f10, 0x6E: .contextMenu, 0x6F: .f12,
        0x71: .f15, 0x72: .insert, 0x73: .home, 0x74: .pageUp, 0x75: .delete, 0x76: .f4,
        0x77: .end, 0x78: .f2, 0x79: .pageDown, 0x7A: .f1, 0x7B: .arrowLeft, 0x7C: .arrowRight,
        0x7D: .arrowDown, 0x7E: .arrowUp,
    ]

    private static let hidTable: [Int: KorePhysicalKey] = {
        var table: [Int: KorePhysicalKey] = [:]
        let letters: [KorePhysicalKey] = [.a, .b, .c, .d, .e, .f, .g, .h, .i, .j, .k, .l, .m,
                                          .n, .o, .p, .q, .r, .s, .t, .u, .v, .w, .x, .y, .z]
        for (index, key) in letters.enumerated() { table[0x04 + index] = key }
        let digits: [KorePhysicalKey] = [.digit1, .digit2, .digit3, .digit4, .digit5,
                                         .digit6, .digit7, .digit8, .digit9, .digit0]
        for (index, key) in digits.enumerated() { table[0x1E + index] = key }
        let functions: [KorePhysicalKey] = [.f1, .f2, .f3, .f4, .f5, .f6, .f7, .f8, .f9, .f10, .f11, .f12]
        for (index, key) in functions.enumerated() { table[0x3A + index] = key }
        let highFunctions: [KorePhysicalKey] = [.f13, .f14, .f15, .f16, .f17, .f18, .f19, .f20, .f21, .f22, .f23, .f24]
        for (index, key) in highFunctions.enumerated() { table[0x68 + index] = key }
        let numpad: [KorePhysicalKey] = [.numpad1, .numpad2, .numpad3, .numpad4, .numpad5,
                                         .numpad6, .numpad7, .numpad8, .numpad9, .numpad0]
        for (index, key) in numpad.enumerated() { table[0x59 + index] = key }
        let rest: [Int: KorePhysicalKey] = [
            0x28: .enter, 0x29: .escape, 0x2A: .backspace, 0x2B: .tab, 0x2C: .space, 0x2D: .minus,
            0x2E: .equal, 0x2F: .bracketLeft, 0x30: .bracketRight, 0x31: .backslash, 0x32: .backslash,
            0x33: .semicolon, 0x34: .quote, 0x35: .backquote, 0x36: .comma, 0x37: .period, 0x38: .slash,
            0x39: .capsLock, 0x46: .printScreen, 0x47: .scrollLock, 0x48: .pause, 0x49: .insert,
            0x4A: .home, 0x4B: .pageUp, 0x4C: .delete, 0x4D: .end, 0x4E: .pageDown, 0x4F: .arrowRight,
            0x50: .arrowLeft, 0x51: .arrowDown, 0x52: .arrowUp, 0x53: .numLock, 0x54: .numpadDivide,
            0x55: .numpadMultiply, 0x56: .numpadSubtract, 0x57: .numpadAdd, 0x58: .numpadEnter,
            0x63: .numpadDecimal, 0x64: .intlBackslash, 0x65: .contextMenu, 0x67: .numpadEqual,
            0x75: .help, 0x7F: .audioVolumeMute, 0x80: .audioVolumeUp, 0x81: .audioVolumeDown,
            0x85: .numpadComma, 0x87: .intlRo, 0x88: .kanaMode, 0x89: .intlYen, 0x8A: .convert,
            0x8B: .nonConvert,
            0xE0: .controlLeft, 0xE1: .shiftLeft, 0xE2: .altLeft, 0xE3: .metaLeft,
            0xE4: .controlRight, 0xE5: .shiftRight, 0xE6: .altRight, 0xE7: .metaRight,
        ]
        table.merge(rest) { $1 }
        return table
    }()
}

/// One key event for `KoreKeyEncoder`, the fields of a `GhosttyKeyEvent`.
public struct KoreKeyEvent: Equatable, Sendable {
    public var action: KoreKeyAction
    public var key: KorePhysicalKey
    public var modifiers: KoreKeyModifiers
    /// Modifiers the layout used to produce `text` (Shift for `A`, Option
    /// for `å`); the encoder does not encode them again.
    public var consumedModifiers: KoreKeyModifiers
    /// What the key types on the current layout, before Control or Meta
    /// are applied. Control characters and macOS function-key characters
    /// (U+F700...U+F8FF) are dropped: the encoder then works from `key`.
    public var text: String
    /// The character of the key with no modifiers (`a` for Shift-a), used
    /// for kitty and modifyOtherKeys sequences; 0 when unknown.
    public var unshiftedCodepoint: UInt32
    /// Part of an IME composition; the encoder writes nothing for it.
    public var composing: Bool

    public init(action: KoreKeyAction = .press, key: KorePhysicalKey, modifiers: KoreKeyModifiers = [],
                consumedModifiers: KoreKeyModifiers = [], text: String = "", unshiftedCodepoint: UInt32? = nil,
                composing: Bool = false) {
        self.action = action
        self.key = key
        self.modifiers = modifiers
        self.consumedModifiers = consumedModifiers
        self.text = Self.typedText(text)
        self.unshiftedCodepoint = unshiftedCodepoint ?? Self.defaultUnshifted(key: key, text: self.text)
        self.composing = composing
    }

    /// `text` without control or function-key characters, which the
    /// encoder must not receive (see `ghostty_key_event_set_utf8`).
    public static func typedText(_ text: String) -> String {
        for scalar in text.unicodeScalars {
            let value = scalar.value
            if value < 0x20 || value == 0x7F || (0x80...0x9F).contains(value) || (0xF700...0xF8FF).contains(value) {
                return ""
            }
        }
        return text
    }

    /// A best guess when the platform gave no unshifted character: the
    /// lowercased single-scalar text, or the key's US-layout character.
    private static func defaultUnshifted(key: KorePhysicalKey, text: String) -> UInt32 {
        let lowered = text.lowercased().unicodeScalars
        if lowered.count == 1, let scalar = lowered.first { return scalar.value }
        return key.usCharacter?.value ?? 0
    }
}

extension KorePhysicalKey {
    /// The unshifted character of this key on a US ANSI layout.
    public var usCharacter: Unicode.Scalar? {
        switch self {
        case .a, .b, .c, .d, .e, .f, .g, .h, .i, .j, .k, .l, .m, .n, .o, .p, .q, .r, .s, .t, .u,
             .v, .w, .x, .y, .z:
            return Unicode.Scalar(UInt8(ascii: "a") + UInt8(rawValue - KorePhysicalKey.a.rawValue))
        case .digit0: return "0"
        case .digit1, .digit2, .digit3, .digit4, .digit5, .digit6, .digit7, .digit8, .digit9:
            return Unicode.Scalar(UInt8(ascii: "1") + UInt8(rawValue - KorePhysicalKey.digit1.rawValue))
        case .backquote: return "`"
        case .backslash: return "\\"
        case .bracketLeft: return "["
        case .bracketRight: return "]"
        case .comma: return ","
        case .equal: return "="
        case .minus: return "-"
        case .period: return "."
        case .quote: return "'"
        case .semicolon: return ";"
        case .slash: return "/"
        case .space: return " "
        default: return nil
        }
    }
}
