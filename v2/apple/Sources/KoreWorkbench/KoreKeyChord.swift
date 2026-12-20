import Foundation

// Key spelling, matched to what `rex keymap --request` prints for Rex 1.0.1.
// client.keymap.txt: "Keys the server can read come back in their standard
// spelling. `cmd+d` and `cmd+[KeyD]` are still different keys: the first
// follows the keyboard layout and the second names a physical key." and "A
// key spelling the server can't read is kept as written".
//
// Observed rules (each is pinned by a test):
// - Modifiers print in the order ctrl, alt, shift, cmd ("ctrl+alt+shift+cmd+x").
// - Modifier names are case-insensitive. ctrl/control, alt/opt/option, shift,
//   cmd/command/super/meta/win. A repeated modifier counts once. Anything
//   else (hyper, fn, C-, M-, lcmd, ...) makes the key unreadable.
// - Whitespace around each `+`-separated part is ignored.
// - Keys are written unshifted, as on a US keycap: `%` and `<` are unreadable,
//   `shift+5` is the readable spelling. Readable characters are a-z (any
//   case, printed lowercase), 0-9 and ' + , - . / ; = > [ \ ] `.
// - Named keys: enter, esc (escape), tab, space, backspace, delete, insert,
//   home, end, pageup (page_up), pagedown (page_down), up, down, left, right,
//   f1-f25 (leading zeros allowed), plus (+), bracketleft ([), bracketright (]).
// - `[Code]` names a physical key by its W3C KeyboardEvent code, matched
//   without regard to case and printed as W3C spells it. Only some codes are
//   readable (see KorePhysicalKey).

/// Modifier keys of a chord. `cmd` is the Command key, which Rex also accepts
/// as super, command, meta, and win.
public struct KoreModifiers: OptionSet, Hashable, Sendable {
    public let rawValue: UInt8
    public init(rawValue: UInt8) { self.rawValue = rawValue }

    public static let ctrl = KoreModifiers(rawValue: 1 << 0)
    public static let alt = KoreModifiers(rawValue: 1 << 1)
    public static let shift = KoreModifiers(rawValue: 1 << 2)
    public static let cmd = KoreModifiers(rawValue: 1 << 3)

    /// The order Rex prints modifiers in.
    public static let canonicalOrder: [(KoreModifiers, String)] = [
        (.ctrl, "ctrl"), (.alt, "alt"), (.shift, "shift"), (.cmd, "cmd"),
    ]

    /// Every spelling Rex reads, lowercased.
    static let aliases: [String: KoreModifiers] = [
        "ctrl": .ctrl, "control": .ctrl,
        "alt": .alt, "opt": .alt, "option": .alt,
        "shift": .shift,
        "cmd": .cmd, "command": .cmd, "super": .cmd, "meta": .cmd, "win": .cmd,
    ]

    /// The modifiers joined in Rex's order, each followed by `+`.
    public var prefix: String {
        KoreModifiers.canonicalOrder.filter { contains($0.0) }.map { $0.1 + "+" }.joined()
    }
}

/// A key named by its physical position, written `[KeyK]` in a binding.
///
/// The raw value is the W3C KeyboardEvent code. The cases are exactly the
/// codes Rex 1.0.1 reads in brackets; the rest of the codes that client.key
/// knows (modifier keys, media keys, NumLock, Fn, ...) are kept as written.
public enum KorePhysicalKey: String, CaseIterable, Hashable, Sendable {
    case backquote = "Backquote", backslash = "Backslash"
    case bracketLeft = "BracketLeft", bracketRight = "BracketRight"
    case comma = "Comma"
    case digit0 = "Digit0", digit1 = "Digit1", digit2 = "Digit2", digit3 = "Digit3", digit4 = "Digit4"
    case digit5 = "Digit5", digit6 = "Digit6", digit7 = "Digit7", digit8 = "Digit8", digit9 = "Digit9"
    case equal = "Equal"
    case intlBackslash = "IntlBackslash", intlRo = "IntlRo", intlYen = "IntlYen"
    case keyA = "KeyA", keyB = "KeyB", keyC = "KeyC", keyD = "KeyD", keyE = "KeyE", keyF = "KeyF"
    case keyG = "KeyG", keyH = "KeyH", keyI = "KeyI", keyJ = "KeyJ", keyK = "KeyK", keyL = "KeyL"
    case keyM = "KeyM", keyN = "KeyN", keyO = "KeyO", keyP = "KeyP", keyQ = "KeyQ", keyR = "KeyR"
    case keyS = "KeyS", keyT = "KeyT", keyU = "KeyU", keyV = "KeyV", keyW = "KeyW", keyX = "KeyX"
    case keyY = "KeyY", keyZ = "KeyZ"
    case minus = "Minus", period = "Period", quote = "Quote", semicolon = "Semicolon", slash = "Slash"
    case backspace = "Backspace", capsLock = "CapsLock", enter = "Enter", space = "Space", tab = "Tab"
    case delete = "Delete", end = "End", home = "Home", insert = "Insert"
    case pageDown = "PageDown", pageUp = "PageUp"
    case arrowDown = "ArrowDown", arrowLeft = "ArrowLeft", arrowRight = "ArrowRight", arrowUp = "ArrowUp"
    case numpad0 = "Numpad0", numpad1 = "Numpad1", numpad2 = "Numpad2", numpad3 = "Numpad3"
    case numpad4 = "Numpad4", numpad5 = "Numpad5", numpad6 = "Numpad6", numpad7 = "Numpad7"
    case numpad8 = "Numpad8", numpad9 = "Numpad9"
    case numpadAdd = "NumpadAdd", numpadComma = "NumpadComma", numpadDecimal = "NumpadDecimal"
    case numpadDivide = "NumpadDivide", numpadEnter = "NumpadEnter", numpadEqual = "NumpadEqual"
    case numpadMultiply = "NumpadMultiply", numpadSubtract = "NumpadSubtract"
    case escape = "Escape"
    case f1 = "F1", f2 = "F2", f3 = "F3", f4 = "F4", f5 = "F5", f6 = "F6", f7 = "F7", f8 = "F8"
    case f9 = "F9", f10 = "F10", f11 = "F11", f12 = "F12", f13 = "F13", f14 = "F14", f15 = "F15"
    case f16 = "F16", f17 = "F17", f18 = "F18", f19 = "F19", f20 = "F20", f21 = "F21", f22 = "F22"
    case f23 = "F23", f24 = "F24", f25 = "F25"
    case pause = "Pause"

    private static let byLowercased: [String: KorePhysicalKey] =
        Dictionary(uniqueKeysWithValues: allCases.map { ($0.rawValue.lowercased(), $0) })

    private static let bySnakeCase: [String: KorePhysicalKey] =
        Dictionary(uniqueKeysWithValues: allCases.map { ($0.snakeCaseName, $0) })

    /// Looks a code up without regard to case, as Rex does (`[keyk]` is `[KeyK]`).
    public init?(code: String) {
        guard let k = KorePhysicalKey.byLowercased[code.lowercased()] else { return nil }
        self = k
    }

    /// Looks up the snake_case name client.key uses for the physical key,
    /// such as `key_a` or `arrow_left`.
    public init?(snakeCase: String) {
        guard let k = KorePhysicalKey.bySnakeCase[snakeCase] else { return nil }
        self = k
    }

    /// The name client.key uses: the code in snake_case (`key_a`, `digit_1`,
    /// `numpad_enter`, `f12`).
    public var snakeCaseName: String {
        if rawValue.hasPrefix("F"), let n = Int(rawValue.dropFirst()) { return "f\(n)" }
        var words: [String] = []
        for ch in rawValue {
            let startsWord = ch.isUppercase || (ch.isNumber && !(words.last?.last?.isNumber ?? false))
            if startsWord || words.isEmpty {
                words.append(ch.lowercased())
            } else {
                words[words.count - 1] += ch.lowercased()
            }
        }
        return words.joined(separator: "_")
    }
}

/// Named keys Rex reads outside brackets.
public enum KoreNamedKey: String, CaseIterable, Hashable, Sendable {
    case enter, esc, tab, space, backspace, delete, insert, home, end, pageup, pagedown
    case up, down, left, right

    static let aliases: [String: KoreNamedKey] = {
        var map = Dictionary(uniqueKeysWithValues: allCases.map { ($0.rawValue, $0) })
        map["escape"] = .esc
        map["page_up"] = .pageup
        map["page_down"] = .pagedown
        return map
    }()
}

/// The key of a chord, without its modifiers.
public enum KoreKey: Hashable, Sendable {
    /// A character key, as it is printed on a US keycap without shift:
    /// a-z, 0-9, or one of ' + , - . / ; = > [ \ ] `.
    case character(Character)
    case named(KoreNamedKey)
    /// F1 through F25, printed `f1` ... `f25`.
    case function(Int)
    /// A key by position, printed `[KeyK]`.
    case physical(KorePhysicalKey)

    public static let readableCharacters: Set<Character> = {
        var s = Set("abcdefghijklmnopqrstuvwxyz0123456789")
        s.formUnion("'+,-./;=>[\\]`")
        return s
    }()

    static let nameAliases: [String: Character] = ["plus": "+", "bracketleft": "[", "bracketright": "]"]

    /// Parses one key name the way Rex does, or nil when Rex can't read it.
    public init?(name raw: String) {
        if raw.count == 1, let ch = raw.first {
            guard ch.isASCII else { return nil }
            let lower = Character(ch.lowercased())
            guard KoreKey.readableCharacters.contains(lower) else { return nil }
            self = .character(lower)
            return
        }
        if raw.count >= 3, raw.hasPrefix("["), raw.hasSuffix("]") {
            guard let p = KorePhysicalKey(code: String(raw.dropFirst().dropLast())) else { return nil }
            self = .physical(p)
            return
        }
        let lower = raw.lowercased()
        if let named = KoreNamedKey.aliases[lower] { self = .named(named); return }
        if let ch = KoreKey.nameAliases[lower] { self = .character(ch); return }
        if lower.hasPrefix("f"), lower.count >= 2 {
            let digits = lower.dropFirst()
            if digits.allSatisfy({ $0.isASCII && $0.isNumber }), let n = Int(digits), (1...25).contains(n) {
                self = .function(n)
                return
            }
        }
        return nil
    }

    /// Rex's standard spelling of the key.
    public var name: String {
        switch self {
        case let .character(c): return String(c)
        case let .named(n): return n.rawValue
        case let .function(n): return "f\(n)"
        case let .physical(p): return "[\(p.rawValue)]"
        }
    }
}

/// One key press with its modifiers, such as `shift+cmd+d`.
public struct KoreKeyChord: Hashable, Sendable, CustomStringConvertible {
    public var modifiers: KoreModifiers
    public var key: KoreKey

    public init(_ key: KoreKey, modifiers: KoreModifiers = []) {
        self.key = key
        self.modifiers = modifiers
    }

    /// Parses a key the way Rex does. Returns nil for a spelling Rex can't
    /// read, which a keymap keeps as written (see `KoreKeySpelling`).
    public init?(_ string: String) {
        guard let parsed = KoreKeyChord.parse(string) else { return nil }
        self = parsed
    }

    /// Rex's standard spelling, such as `ctrl+alt+shift+cmd+x` or `cmd+[KeyK]`.
    public var description: String { modifiers.prefix + key.name }

    private static func parse(_ string: String) -> KoreKeyChord? {
        let whole = string.trimmingCharacters(in: .whitespacesAndNewlines)
        if whole == "+" { return KoreKeyChord(.character("+")) }
        var modifierParts: [Substring]
        var keyPart: String
        if whole.hasSuffix("++") {
            // `cmd++` is cmd with the + key. `++` alone has an empty modifier
            // and Rex can't read it.
            let head = whole.dropLast(2)
            modifierParts = head.split(separator: "+", omittingEmptySubsequences: false)
            keyPart = "+"
        } else {
            var parts = whole.split(separator: "+", omittingEmptySubsequences: false)
            keyPart = String(parts.removeLast())
            modifierParts = parts
        }
        var mods: KoreModifiers = []
        for part in modifierParts {
            let name = part.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard let m = KoreModifiers.aliases[name] else { return nil }
            mods.insert(m)
        }
        keyPart = keyPart.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !keyPart.isEmpty, let key = KoreKey(name: keyPart) else { return nil }
        return KoreKeyChord(key, modifiers: mods)
    }
}

/// One element of a binding's `keys`: a key Rex can read, in its standard
/// spelling, or a spelling it can't read, kept exactly as written.
///
/// client.keymap.txt: "A key spelling the server can't read is kept as
/// written, in either list, so a newer client keeps its keys. Only a removal
/// with the same spelling can take it off."
public enum KoreKeySpelling: Hashable, Sendable, CustomStringConvertible {
    case chord(KoreKeyChord)
    case unreadable(String)

    public init(_ string: String) {
        if let chord = KoreKeyChord(string) {
            self = .chord(chord)
        } else {
            self = .unreadable(string)
        }
    }

    public var chord: KoreKeyChord? {
        if case let .chord(c) = self { return c }
        return nil
    }

    public var isReadable: Bool { chord != nil }

    /// The spelling Rex reports: standard for a readable key, as written otherwise.
    public var description: String {
        switch self {
        case let .chord(c): return c.description
        case let .unreadable(s): return s
        }
    }
}

/// The keys of one binding, pressed in order. One element for a plain key.
public struct KoreKeySequence: Hashable, Sendable, CustomStringConvertible {
    public var keys: [KoreKeySpelling]

    public init(_ keys: [KoreKeySpelling]) { self.keys = keys }

    /// Builds a sequence from a binding's `keys` array, one key per element.
    /// An element is never split: client.keymap.txt says the server "doesn't
    /// split an element such as `ctrl+b>c`. It treats it as a key it can't read."
    public init(elements: [String]) {
        self.keys = elements.map(KoreKeySpelling.init)
    }

    /// Parses the configuration file's spelling, where `>` joins the keys of a
    /// sequence (`ctrl+a>c`). A `>` right after `+` or at the start of a key
    /// is the > key itself, so `cmd+>` and `ctrl+a>>` read as one would expect.
    public init(configSpelling: String) {
        var elements: [String] = []
        var current = ""
        for ch in configSpelling {
            if ch == ">", !current.isEmpty, !current.hasSuffix("+") {
                elements.append(current)
                current = ""
            } else {
                current.append(ch)
            }
        }
        elements.append(current)
        self.init(elements: elements)
    }

    public var isSequence: Bool { keys.count > 1 }
    public var isReadable: Bool { keys.allSatisfy(\.isReadable) }

    /// The elements in Rex's standard spelling, as a binding's `keys` reports them.
    public var elements: [String] { keys.map(\.description) }

    /// The keys joined by spaces, as a diagnostic's `key` spells a sequence
    /// ("ctrl+a b", client.keymap.txt).
    public var description: String { elements.joined(separator: " ") }

    /// The keys joined by `>`, as the configuration file writes a sequence.
    public var configSpelling: String { elements.joined(separator: ">") }

    public func hasPrefix(_ prefix: [KoreKeySpelling]) -> Bool {
        prefix.count <= keys.count && Array(keys.prefix(prefix.count)) == prefix
    }
}

/// A key as the configuration file writes it, with an optional mode:
/// `resize/left` binds left inside mode `resize` (client.keymap.txt: "The
/// configuration file writes a key in a mode as `resize/left`").
public struct KoreModeKey: Hashable, Sendable, CustomStringConvertible {
    public var mode: String?
    public var sequence: KoreKeySequence

    public init(mode: String?, sequence: KoreKeySequence) {
        self.mode = mode
        self.sequence = sequence
    }

    /// Splits `mode/key`. The text before the first `/` is a mode only when
    /// it is a valid mode name and a key follows, so `cmd+/` and `/` stay keys.
    public init(configSpelling: String) {
        if let slash = configSpelling.firstIndex(of: "/") {
            let head = String(configSpelling[..<slash])
            let tail = String(configSpelling[configSpelling.index(after: slash)...])
            if KoreKeymap.isValidModeName(head), !tail.isEmpty {
                self.init(mode: head, sequence: KoreKeySequence(configSpelling: tail))
                return
            }
        }
        self.init(mode: nil, sequence: KoreKeySequence(configSpelling: configSpelling))
    }

    /// The configuration file's spelling, such as `resize/left` or `ctrl+a>c`.
    public var configSpelling: String {
        (mode.map { $0 + "/" } ?? "") + sequence.configSpelling
    }

    /// Spelling used inside Rex's messages: the mode prefix and space-joined keys
    /// (`"resize/ctrl+b c"`).
    public var description: String {
        (mode.map { $0 + "/" } ?? "") + sequence.description
    }
}
