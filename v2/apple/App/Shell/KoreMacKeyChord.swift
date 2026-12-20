#if os(macOS)
import AppKit
import SwiftUI
import KoreTerminalCore
import KoreWorkbench

/// Turns AppKit key events into the chords the keymap binds, and chords
/// back into menu shortcuts and glyphs.
///
/// A key press has two spellings, as in Rex: the key the layout types,
/// read without Shift or Option the way a US keycap prints it (`cmd+]`
/// for Command-Shift-] too, with Shift kept as a modifier), and the key's
/// position (`cmd+[BracketRight]`). A layout that types no readable
/// character for a letter or digit key (Cyrillic, Greek, ...) falls back
/// to the key a US layout has there, so the defaults keep working.
enum KoreMacKeyChord {
    static func modifiers(_ flags: NSEvent.ModifierFlags) -> KoreModifiers {
        var mods: KoreModifiers = []
        if flags.contains(.control) { mods.insert(.ctrl) }
        if flags.contains(.option) { mods.insert(.alt) }
        if flags.contains(.shift) { mods.insert(.shift) }
        if flags.contains(.command) { mods.insert(.cmd) }
        return mods
    }

    /// The key at a macOS virtual key code, by its W3C code.
    static func physicalKey(_ keyCode: UInt16) -> KoreWorkbench.KorePhysicalKey? {
        guard let key = KoreTerminalCore.KorePhysicalKey(macKeyCode: keyCode) else { return nil }
        return physicalKey(key)
    }

    static func physicalKey(_ key: KoreTerminalCore.KorePhysicalKey) -> KoreWorkbench.KorePhysicalKey? {
        // The terminal's case names are the W3C codes in lower camel case,
        // with letters as bare `a`...`z`.
        let name = String(describing: key)
        let code = name.count == 1 ? "Key" + name.uppercased() : name.prefix(1).uppercased() + name.dropFirst()
        return KoreWorkbench.KorePhysicalKey(code: code)
    }

    private static let namedKeys: [UInt16: KoreNamedKey] = [
        0x24: .enter, 0x4C: .enter, 0x35: .esc, 0x30: .tab, 0x31: .space, 0x33: .backspace,
        0x75: .delete, 0x72: .insert, 0x73: .home, 0x77: .end, 0x74: .pageup, 0x79: .pagedown,
        0x7B: .left, 0x7C: .right, 0x7D: .down, 0x7E: .up,
    ]

    /// What a US layout types at a physical key, unshifted.
    private static let usCharacters: [KoreWorkbench.KorePhysicalKey: Character] = {
        var map: [KoreWorkbench.KorePhysicalKey: Character] = [
            .backquote: "`", .backslash: "\\", .bracketLeft: "[", .bracketRight: "]", .comma: ",",
            .equal: "=", .minus: "-", .period: ".", .quote: "'", .semicolon: ";", .slash: "/",
        ]
        for key in KoreWorkbench.KorePhysicalKey.allCases {
            let code = key.rawValue
            if code.hasPrefix("Key"), code.count == 4 { map[key] = Character(code.suffix(1).lowercased()) }
            if code.hasPrefix("Digit"), code.count == 6 { map[key] = Character(String(code.suffix(1))) }
        }
        return map
    }()

    /// The key the layout types, or nil when it types nothing the keymap
    /// can read.
    static func layoutKey(_ event: NSEvent, physical: KoreWorkbench.KorePhysicalKey?) -> KoreKey? {
        if let named = namedKeys[event.keyCode] { return .named(named) }
        if let physical, physical.rawValue.hasPrefix("F"), let n = Int(physical.rawValue.dropFirst()) {
            return .function(n)
        }
        if let typed = event.characters(byApplyingModifiers: [])?.lowercased(), typed.count == 1,
           let ch = typed.first, ch.isASCII, KoreKey.readableCharacters.contains(ch) {
            return .character(ch)
        }
        if let physical, let ch = usCharacters[physical] { return .character(ch) }
        return nil
    }

    /// The press the router sees for a key-down, or nil for a key it can't
    /// name at all.
    static func press(for event: NSEvent) -> KoreKeyPress? {
        guard event.type == .keyDown else { return nil }
        let mods = modifiers(event.modifierFlags)
        let physical = physicalKey(event.keyCode)
        let physicalChord = physical.map { KoreKeyChord(.physical($0), modifiers: mods) }
        guard let key = layoutKey(event, physical: physical) else {
            return physicalChord.map { KoreKeyPress($0, isRepeat: event.isARepeat) }
        }
        return KoreKeyPress(KoreKeyChord(key, modifiers: mods), physical: physicalChord, isRepeat: event.isARepeat)
    }

    // MARK: Menus

    static func keyboardShortcut(_ chord: KoreKeyChord) -> KeyboardShortcut? {
        // Rex shows shift+cmd+= as ⌘+, the key the shifted = types; other
        // shifted keys keep ⇧ (⇧⌘, for Diagnostics).
        if case .character("=") = chord.key, chord.modifiers.contains(.shift) {
            var mods: EventModifiers = []
            if chord.modifiers.contains(.ctrl) { mods.insert(.control) }
            if chord.modifiers.contains(.alt) { mods.insert(.option) }
            if chord.modifiers.contains(.cmd) { mods.insert(.command) }
            return KeyboardShortcut("+", modifiers: mods)
        }
        let equivalent: KeyEquivalent
        switch chord.key {
        case .character(let c):
            equivalent = KeyEquivalent(c)
        case .physical(let p):
            guard let c = usCharacters[p] else { return nil }
            equivalent = KeyEquivalent(c)
        case .function:
            return nil
        case .named(let n):
            switch n {
            case .enter: equivalent = .return
            case .esc: equivalent = .escape
            case .tab: equivalent = .tab
            case .space: equivalent = .space
            case .backspace: equivalent = .delete
            case .delete: equivalent = .deleteForward
            case .home: equivalent = .home
            case .end: equivalent = .end
            case .pageup: equivalent = .pageUp
            case .pagedown: equivalent = .pageDown
            case .up: equivalent = .upArrow
            case .down: equivalent = .downArrow
            case .left: equivalent = .leftArrow
            case .right: equivalent = .rightArrow
            case .insert: return nil
            }
        }
        var mods: EventModifiers = []
        if chord.modifiers.contains(.ctrl) { mods.insert(.control) }
        if chord.modifiers.contains(.alt) { mods.insert(.option) }
        if chord.modifiers.contains(.shift) { mods.insert(.shift) }
        if chord.modifiers.contains(.cmd) { mods.insert(.command) }
        return KeyboardShortcut(equivalent, modifiers: mods)
    }

    /// The chord as a menu prints it: `⇧⌘D`, `⌃⇥`, `⌘1`.
    static func glyphs(_ chord: KoreKeyChord) -> String {
        var out = ""
        if chord.modifiers.contains(.ctrl) { out += "⌃" }
        if chord.modifiers.contains(.alt) { out += "⌥" }
        if chord.modifiers.contains(.shift) { out += "⇧" }
        if chord.modifiers.contains(.cmd) { out += "⌘" }
        switch chord.key {
        case .character(let c): out += String(c).uppercased()
        case .physical(let p): out += usCharacters[p].map { String($0).uppercased() } ?? p.rawValue
        case .function(let n): out += "F\(n)"
        case .named(let n):
            let names: [KoreNamedKey: String] = [
                .enter: "↩", .esc: "⎋", .tab: "⇥", .space: "Space", .backspace: "⌫", .delete: "⌦",
                .insert: "Ins", .home: "↖", .end: "↘", .pageup: "⇞", .pagedown: "⇟",
                .up: "↑", .down: "↓", .left: "←", .right: "→",
            ]
            out += names[n] ?? n.rawValue
        }
        return out
    }

    // MARK: pane.send_key

    /// The terminal key event for a binding-style spelling such as `ctrl+u`
    /// or `alt+b`, for `pane.send_key`.
    static func keyEvent(forSpelling spelling: String) -> KoreKeyEvent? {
        guard let chord = KoreKeyChord(spelling) else { return nil }
        var mods: KoreKeyModifiers = []
        if chord.modifiers.contains(.ctrl) { mods.insert(.control) }
        if chord.modifiers.contains(.alt) { mods.insert(.option) }
        if chord.modifiers.contains(.shift) { mods.insert(.shift) }
        if chord.modifiers.contains(.cmd) { mods.insert(.command) }
        let key: KoreTerminalCore.KorePhysicalKey
        var text = ""
        switch chord.key {
        case .character(let c):
            guard let p = KoreTerminalCore.KorePhysicalKey.allCases.first(where: {
                physicalKey($0).flatMap { usCharacters[$0] } == c
            }) else { return nil }
            key = p
            text = String(c)
        case .physical(let p):
            guard let t = KoreTerminalCore.KorePhysicalKey.allCases.first(where: { physicalKey($0) == p }) else { return nil }
            key = t
            text = usCharacters[p].map(String.init) ?? ""
        case .function(let n):
            guard let t = KoreTerminalCore.KorePhysicalKey.allCases.first(where: { String(describing: $0) == "f\(n)" }) else { return nil }
            key = t
        case .named(let n):
            let map: [KoreNamedKey: KoreTerminalCore.KorePhysicalKey] = [
                .enter: .enter, .esc: .escape, .tab: .tab, .space: .space, .backspace: .backspace,
                .delete: .delete, .insert: .insert, .home: .home, .end: .end, .pageup: .pageUp,
                .pagedown: .pageDown, .up: .arrowUp, .down: .arrowDown, .left: .arrowLeft, .right: .arrowRight,
            ]
            guard let t = map[n] else { return nil }
            key = t
            if n == .space { text = " " }
        }
        if mods.contains(.shift), text.count == 1 { text = text.uppercased() }
        return KoreKeyEvent(action: .press, key: key, modifiers: mods,
                            consumedModifiers: mods.intersection(.shift), text: text)
    }
}
#endif
