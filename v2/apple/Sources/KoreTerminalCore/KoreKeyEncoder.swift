import Foundation
import KoreProtocol

/// Terminal modes that change how keys are encoded. `KoreVTEngine` reads
/// them from its terminal before every key; panes without an engine build
/// them from the daemon's `mode_bits` (`init(modeBits:)`).
public struct KoreKeyEncoderOptions: Equatable, Sendable {
    /// DECCKM (mode 1): arrows, Home and End send `ESC O x`.
    public var cursorKeyApplication = false
    /// DECKPAM (mode 66): the keypad sends application sequences.
    public var keypadKeyApplication = false
    /// Mode 1036: Alt (Meta) prefixes the key with ESC. On by default, as
    /// in xterm and Ghostty.
    public var altEscPrefix = true
    /// xterm `modifyOtherKeys` level 2.
    public var modifyOtherKeys2 = false
    /// DECBKM (mode 67): Backspace sends BS (0x08) instead of DEL.
    public var backarrowSendsBS = false
    public var kittyFlags: KoreKittyKeyFlags = []

    public init(cursorKeyApplication: Bool = false, keypadKeyApplication: Bool = false, altEscPrefix: Bool = true,
                modifyOtherKeys2: Bool = false, backarrowSendsBS: Bool = false, kittyFlags: KoreKittyKeyFlags = []) {
        self.cursorKeyApplication = cursorKeyApplication
        self.keypadKeyApplication = keypadKeyApplication
        self.altEscPrefix = altEscPrefix
        self.modifyOtherKeys2 = modifyOtherKeys2
        self.backarrowSendsBS = backarrowSendsBS
        self.kittyFlags = kittyFlags
    }

    /// From the daemon's `mode_bits`, which carry only DECCKM and whether
    /// any kitty flags are set (taken as the base flag, disambiguate).
    public init(modeBits: UInt32) {
        cursorKeyApplication = modeBits & KoreTerminalMode.appCursorKeys != 0
        kittyFlags = modeBits & KoreTerminalMode.kittyKeyboard != 0 ? .disambiguate : []
    }
}

/// Ctrl+[, Ctrl+I and Ctrl+M in the legacy encoding: ESC, TAB and CR, as
/// in xterm, Terminal.app and iTerm2, which vim and readline users rely on
/// (Ctrl+[ as Escape).
///
/// libghostty-vt 1.1.0 sends `CSI 91;5u`, `CSI 105;5u` and `CSI 109;5u`
/// for them even with no kitty flags and no modifyOtherKeys: its
/// `ctrlSeq` (src/input/key_encode.zig) leaves `[`, `i` and `m` out of the
/// C0 table on purpose, following Paul Evans's fixterms, and its unit
/// test "legacy: fixterm awkward letters" expects exactly those CSI u
/// forms for the inputs Ghostty's macOS app builds (`utf8 = "["`, Control
/// stripped from the text). No choice of text, unshifted codepoint,
/// consumed modifiers or key reaches the C0 byte, so `KoreKeyEncoder`
/// substitutes it here, only in the legacy encoding; with kitty flags or
/// modifyOtherKeys 2 the library's sequences stand.
enum KoreLegacyControlKey {
    /// The C0 byte for a Ctrl+[ / Ctrl+I / Ctrl+M press, or nil.
    static func byte(for key: KoreKeyEvent) -> UInt8? {
        guard key.action != .release, !key.composing else { return nil }
        let mods = key.modifiers.core
        // Exactly Control, optionally with Option (the Alt prefix is
        // decided by the library); Shift or Command select CSI u.
        guard mods.contains(.control), mods.subtracting([.control, .option]).isEmpty else { return nil }
        // Like the library's ctrlSeq: the single typed ASCII byte, else the
        // key's own character. The fallback to the key is kept for the
        // letters only, so Ctrl+ш on a Russian layout is Ctrl+I as Ctrl+с
        // is Ctrl+C; punctuation moves between layouts, so Ctrl+[ needs a
        // typed "[" (or no text): Ctrl+ü on the German key where US has
        // [ is not Escape.
        let typed = Array(key.text.utf8)
        let character: Unicode.Scalar?
        if typed.count == 1 {
            character = Unicode.Scalar(typed[0])
        } else if typed.isEmpty || key.key == .i || key.key == .m {
            character = key.key.usCharacter
        } else {
            character = nil
        }
        // Caps Lock types I and M; they are the same keys.
        switch character.map({ Character($0).lowercased() }) {
        case "[": return 0x1B
        case "i": return 0x09
        case "m": return 0x0D
        default: return nil
        }
    }
}

#if !(targetEnvironment(simulator) && arch(x86_64))
import GhosttyVt

/// Encodes key events into the bytes a program reads from its PTY, with
/// libghostty-vt's key encoder (`ghostty_key_encoder_*`): legacy xterm
/// sequences, modifyOtherKeys, or the kitty keyboard protocol, as the
/// terminal's modes select.
///
/// `KoreVTEngine.encodeKey` owns one and syncs it from the terminal before
/// every event; a standalone encoder is configured through `options`.
///
/// Not thread-safe; confine it to one thread like the engine.
public final class KoreKeyEncoder {
    private let encoder: GhosttyKeyEncoder
    private let event: GhosttyKeyEvent
    private var scratch = [UInt8](repeating: 0, count: 128)
    /// The kitty flags and modifyOtherKeys state the encoder is using:
    /// from `options`, or from the terminal after `sync(from:)`.
    private var activeKittyFlags: KoreKittyKeyFlags = []
    private var activeModifyOtherKeys2 = false

    /// Which Option keys act as Alt. Never read from the terminal; the app
    /// setting decides (`KoreOptionAsAlt.effective()`, which resolves
    /// `automatic` for the keyboard layout).
    public var optionAsAlt: KoreOptionAsAlt = .none {
        didSet { applyOptionAsAlt() }
    }

    public var options = KoreKeyEncoderOptions() {
        didSet { applyOptions() }
    }

    public init(options: KoreKeyEncoderOptions = KoreKeyEncoderOptions(), optionAsAlt: KoreOptionAsAlt = .none) {
        var encoder: GhosttyKeyEncoder?
        precondition(ghostty_key_encoder_new(nil, &encoder) == GHOSTTY_SUCCESS && encoder != nil)
        self.encoder = encoder!
        var event: GhosttyKeyEvent?
        precondition(ghostty_key_event_new(nil, &event) == GHOSTTY_SUCCESS && event != nil)
        self.event = event!
        self.options = options
        self.optionAsAlt = optionAsAlt
        applyOptions()
        applyOptionAsAlt()
    }

    deinit {
        ghostty_key_event_free(event)
        ghostty_key_encoder_free(encoder)
    }

    /// Takes every mode libghostty tracks for keys from `terminal`: DECCKM,
    /// keypad mode, DECBKM, mode 1035, alt-esc-prefix (1036),
    /// modifyOtherKeys and the kitty flags of the active screen. `options`
    /// is not updated; Option-as-Alt is kept.
    func sync(from terminal: GhosttyTerminal) {
        _ = ghostty_key_encoder_set_from_terminal(encoder, terminal)
        // set_from_terminal resets it to false.
        applyOptionAsAlt()
        var flags: UInt8 = 0
        activeKittyFlags = ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS, &flags) == GHOSTTY_SUCCESS
            ? KoreKittyKeyFlags(rawValue: flags) : []
        var modifyOtherKeys = false
        activeModifyOtherKeys2 = ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_MODIFY_OTHER_KEYS_STATE_2,
                                                      &modifyOtherKeys) == GHOSTTY_SUCCESS && modifyOtherKeys
    }

    /// The bytes for `key`; empty when the key sends nothing (a bare
    /// modifier, a release outside kitty report-events, a composing key).
    public func encode(_ key: KoreKeyEvent) -> Data {
        if let byte = KoreLegacyControlKey.byte(for: key), activeKittyFlags.isEmpty, !activeModifyOtherKeys2 {
            // The library's own C0 path decides the Alt prefix (Option as
            // Alt, which side, mode 1036): Ctrl+Alt+A is `ESC 01` or `01`.
            var probe = key
            probe.key = .a
            probe.text = "a"
            probe.unshiftedCodepoint = 0x61
            let control = libraryEncode(probe)
            guard control.last == 0x01 else { return libraryEncode(key) }
            return control.dropLast() + Data([byte])
        }
        return libraryEncode(key)
    }

    private func libraryEncode(_ key: KoreKeyEvent) -> Data {
        _ = ghostty_key_event_set_action(event, Self.action(key.action))
        _ = ghostty_key_event_set_key(event, GhosttyKey(rawValue: GhosttyKey.RawValue(key.key.rawValue)))
        _ = ghostty_key_event_set_mods(event, GhosttyMods(key.modifiers.rawValue))
        _ = ghostty_key_event_set_consumed_mods(event, GhosttyMods(key.consumedModifiers.rawValue))
        _ = ghostty_key_event_set_composing(event, key.composing)
        _ = ghostty_key_event_set_unshifted_codepoint(event, key.unshiftedCodepoint)
        var utf8 = Array(KoreKeyEvent.typedText(key.text).utf8)
        // The event borrows the text, so encode while the bytes are pinned
        // and clear it before they go away.
        return utf8.withUnsafeMutableBufferPointer { text -> Data in
            _ = ghostty_key_event_set_utf8(event, GhosttyString(ptr: UnsafePointer(text.baseAddress), len: text.count))
            defer { _ = ghostty_key_event_set_utf8(event, GhosttyString(ptr: nil, len: 0)) }
            for _ in 0..<2 {
                var written = 0
                let result = scratch.withUnsafeMutableBufferPointer {
                    ghostty_key_encoder_encode(encoder, event, $0.baseAddress, $0.count, &written)
                }
                if result == GHOSTTY_SUCCESS { return Data(scratch.prefix(written)) }
                guard result == GHOSTTY_OUT_OF_SPACE, written > scratch.count else { break }
                scratch = [UInt8](repeating: 0, count: written)
            }
            return Data()
        }
    }

    private func applyOptions() {
        activeKittyFlags = options.kittyFlags
        activeModifyOtherKeys2 = options.modifyOtherKeys2
        set(GHOSTTY_KEY_ENCODER_OPT_CURSOR_KEY_APPLICATION, options.cursorKeyApplication)
        set(GHOSTTY_KEY_ENCODER_OPT_KEYPAD_KEY_APPLICATION, options.keypadKeyApplication)
        set(GHOSTTY_KEY_ENCODER_OPT_ALT_ESC_PREFIX, options.altEscPrefix)
        set(GHOSTTY_KEY_ENCODER_OPT_MODIFY_OTHER_KEYS_STATE_2, options.modifyOtherKeys2)
        set(GHOSTTY_KEY_ENCODER_OPT_BACKARROW_KEY_MODE, options.backarrowSendsBS)
        var flags = GhosttyKittyKeyFlags(options.kittyFlags.rawValue)
        _ = ghostty_key_encoder_set(encoder, GHOSTTY_KEY_ENCODER_OPT_KITTY_FLAGS, &flags)
    }

    private func set(_ option: GhosttyKeyEncoderOption, _ value: Bool) {
        var value = value
        _ = ghostty_key_encoder_set(encoder, option, &value)
    }

    private func applyOptionAsAlt() {
        var value: GhosttyOptionAsAlt
        switch optionAsAlt {
        // Unresolved automatic composes, the safe choice for unknown layouts.
        case .none, .automatic: value = GHOSTTY_OPTION_AS_ALT_FALSE
        case .both: value = GHOSTTY_OPTION_AS_ALT_TRUE
        case .left: value = GHOSTTY_OPTION_AS_ALT_LEFT
        case .right: value = GHOSTTY_OPTION_AS_ALT_RIGHT
        }
        _ = ghostty_key_encoder_set(encoder, GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT, &value)
    }

    private static func action(_ action: KoreKeyAction) -> GhosttyKeyAction {
        switch action {
        case .press: return GHOSTTY_KEY_ACTION_PRESS
        case .release: return GHOSTTY_KEY_ACTION_RELEASE
        case .repeat: return GHOSTTY_KEY_ACTION_REPEAT
        }
    }
}
#else
/// The x86_64 iOS simulator has no libghostty-vt: a legacy-only encoder
/// (`KoreFallbackKeyEncoding`) so the hardware keyboard still works.
public final class KoreKeyEncoder {
    public var optionAsAlt: KoreOptionAsAlt = .none
    public var options = KoreKeyEncoderOptions()

    public init(options: KoreKeyEncoderOptions = KoreKeyEncoderOptions(), optionAsAlt: KoreOptionAsAlt = .none) {
        self.options = options
        self.optionAsAlt = optionAsAlt
    }

    public func encode(_ key: KoreKeyEvent) -> Data {
        KoreFallbackKeyEncoding.encode(key, options: options, optionAsAlt: optionAsAlt)
    }
}
#endif

/// Legacy key encoding in Swift over `KoreTerminalInput.key`, for builds
/// without libghostty-vt (the x86_64 iOS simulator). Compiled everywhere
/// so it is tested.
enum KoreFallbackKeyEncoding {
    static func encode(_ key: KoreKeyEvent, options: KoreKeyEncoderOptions, optionAsAlt: KoreOptionAsAlt) -> Data {
        guard key.action != .release, !key.composing, !key.key.isModifier else { return Data() }
        let control = key.modifiers.contains(.control)
        let alt = optionAsAlt.treatsOptionAsAlt(key.modifiers)
        var data: Data
        if !key.text.isEmpty, !control {
            // Text the key typed comes first: a key that carries text is
            // that text (Option composing, a layout character).
            data = Data(key.text.utf8)
        } else if let special = special(key.key) {
            data = KoreTerminalInput.key(special, control: control, applicationCursorKeys: options.cursorKeyApplication)
        } else if control, let byte = KoreLegacyControlKey.byte(for: key) {
            data = Data([byte])
        } else if control, let scalar = key.key.usCharacter {
            data = KoreTerminalInput.key(.character(String(scalar)), control: true)
        } else {
            data = Data(key.text.utf8)
        }
        if alt, !data.isEmpty, options.altEscPrefix { data.insert(0x1B, at: 0) }
        return data
    }

    private static func special(_ key: KorePhysicalKey) -> KoreTerminalKey? {
        switch key {
        case .enter, .numpadEnter: return .enter
        case .tab: return .tab
        case .backspace: return .backspace
        case .escape: return .escape
        case .arrowUp: return .arrowUp
        case .arrowDown: return .arrowDown
        case .arrowLeft: return .arrowLeft
        case .arrowRight: return .arrowRight
        case .home: return .home
        case .end: return .end
        case .pageUp: return .pageUp
        case .pageDown: return .pageDown
        case .delete: return .deleteForward
        case .insert: return .insert
        case .f1: return .f1
        case .f2: return .f2
        case .f3: return .f3
        case .f4: return .f4
        case .f5: return .f5
        case .f6: return .f6
        case .f7: return .f7
        case .f8: return .f8
        case .f9: return .f9
        case .f10: return .f10
        case .f11: return .f11
        case .f12: return .f12
        default: return nil
        }
    }
}
