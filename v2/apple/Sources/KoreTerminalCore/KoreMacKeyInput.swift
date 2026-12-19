#if os(macOS)
import AppKit
import Carbon

/// Turns AppKit key events into `KoreKeyEvent`s the way Ghostty's macOS
/// `SurfaceView` does: the physical key comes from the virtual key code,
/// the text from the layout (with Control removed, so the encoder applies
/// Control itself), and Option is removed before translation when it acts
/// as Alt.
public enum KoreMacKeyInput {
    /// Device-dependent bits of `NSEvent.ModifierFlags` (IOKit's
    /// `NX_DEVICE*KEYMASK`) that tell left and right modifiers apart.
    private enum Device {
        static let leftControl: UInt = 0x0001
        static let leftShift: UInt = 0x0002
        static let rightShift: UInt = 0x0004
        static let leftCommand: UInt = 0x0008
        static let rightCommand: UInt = 0x0010
        static let leftOption: UInt = 0x0020
        static let rightOption: UInt = 0x0040
        static let rightControl: UInt = 0x2000
    }

    /// The ID of the keyboard layout in use (`com.apple.keylayout.US`, ...),
    /// which is the layout under an input method such as Pinyin.
    public static func currentKeyboardLayoutID() -> String? {
        guard let source = TISCopyCurrentKeyboardLayoutInputSource()?.takeRetainedValue(),
              let pointer = TISGetInputSourceProperty(source, kTISPropertyInputSourceID) else { return nil }
        return Unmanaged<CFString>.fromOpaque(pointer).takeUnretainedValue() as String
    }

    /// The ID of the selected input source (a layout or an input method's
    /// mode). A key that changes it switched input sources and is not
    /// sent, as Ghostty checks around `interpretKeyEvents`.
    public static func currentInputSourceID() -> String? {
        guard let source = TISCopyCurrentKeyboardInputSource()?.takeRetainedValue(),
              let pointer = TISGetInputSourceProperty(source, kTISPropertyInputSourceID) else { return nil }
        return Unmanaged<CFString>.fromOpaque(pointer).takeUnretainedValue() as String
    }

    public static func modifiers(_ flags: NSEvent.ModifierFlags) -> KoreKeyModifiers {
        var mods: KoreKeyModifiers = []
        let raw = flags.rawValue
        // As Ghostty's ghosttyMods: the right-side bit follows the right
        // device bit, also while the left key is held too.
        func side(_ flag: NSEvent.ModifierFlags, _ mod: KoreKeyModifiers, left _: UInt, right: UInt, _ rightMod: KoreKeyModifiers) {
            guard flags.contains(flag) else { return }
            mods.insert(mod)
            if raw & right != 0 { mods.insert(rightMod) }
        }
        side(.shift, .shift, left: Device.leftShift, right: Device.rightShift, .rightShift)
        side(.control, .control, left: Device.leftControl, right: Device.rightControl, .rightControl)
        side(.option, .option, left: Device.leftOption, right: Device.rightOption, .rightOption)
        side(.command, .command, left: Device.leftCommand, right: Device.rightCommand, .rightCommand)
        if flags.contains(.capsLock) { mods.insert(.capsLock) }
        return mods
    }

    /// The event to hand `interpretKeyEvents`: `event` itself, or a copy
    /// without Option when Option acts as Alt, so the layout types `a`
    /// for Option-a instead of `å` (or starting a dead key).
    public static func translationEvent(_ event: NSEvent, optionAsAlt: KoreOptionAsAlt) -> NSEvent {
        guard event.type == .keyDown || event.type == .keyUp,
              optionAsAlt.treatsOptionAsAlt(modifiers(event.modifierFlags)) else { return event }
        let flags = event.modifierFlags.subtracting(.option)
        return NSEvent.keyEvent(
            with: event.type, location: event.locationInWindow, modifierFlags: flags,
            timestamp: event.timestamp, windowNumber: event.windowNumber, context: nil,
            characters: event.characters(byApplyingModifiers: flags) ?? "",
            charactersIgnoringModifiers: event.charactersIgnoringModifiers ?? "",
            isARepeat: event.isARepeat, keyCode: event.keyCode
        ) ?? event
    }

    /// What the key types for the encoder: Control is taken off a control
    /// character (the encoder applies it), and function-key characters
    /// (U+F700...U+F8FF) are dropped.
    public static func characters(_ event: NSEvent) -> String {
        guard let characters = event.characters else { return "" }
        if characters.unicodeScalars.count == 1, let scalar = characters.unicodeScalars.first {
            if scalar.value < 0x20 {
                return event.characters(byApplyingModifiers: event.modifierFlags.subtracting(.control)) ?? ""
            }
            if (0xF700...0xF8FF).contains(scalar.value) { return "" }
        }
        return characters
    }

    /// The `KoreKeyEvent` for a key-down or key-up. `translation` is the
    /// event the layout translated (see `translationEvent`), `text` what it
    /// typed (nil: the translation's characters).
    public static func keyEvent(_ event: NSEvent, translation: NSEvent? = nil, action: KoreKeyAction? = nil,
                                text: String? = nil, composing: Bool = false) -> KoreKeyEvent {
        let translation = translation ?? event
        let resolvedAction = action ?? (event.type == .keyUp ? .release : event.isARepeat ? .repeat : .press)
        // Ghostty: the modifiers used to translate the event, without
        // Control and Command, which never take part in translation.
        let consumed = modifiers(translation.modifierFlags).subtracting([.control, .command, .rightControl, .rightCommand])
        var unshifted: UInt32?
        if event.type == .keyDown || event.type == .keyUp,
           let scalar = event.characters(byApplyingModifiers: [])?.unicodeScalars.first {
            unshifted = scalar.value
        }
        // A release carries no text, as in Ghostty (keyUp sends none): the
        // kitty encoder would otherwise report it as associated text.
        let typed = resolvedAction == .release ? "" : (text ?? characters(translation))
        return KoreKeyEvent(action: resolvedAction, key: KorePhysicalKey(macKeyCode: event.keyCode) ?? .unidentified,
                            modifiers: modifiers(event.modifierFlags), consumedModifiers: consumed,
                            text: typed, unshiftedCodepoint: unshifted,
                            composing: composing)
    }

    /// For a `flagsChanged` event: the modifier key and whether it went
    /// down or up, from the side-specific device bits. Nil for anything
    /// that is not a modifier key.
    public static func modifierKeyEvent(_ event: NSEvent) -> KoreKeyEvent? {
        guard event.type == .flagsChanged, let key = KorePhysicalKey(macKeyCode: event.keyCode), key.isModifier else { return nil }
        let raw = event.modifierFlags.rawValue
        let down: Bool
        switch key {
        case .shiftLeft: down = raw & Device.leftShift != 0
        case .shiftRight: down = raw & Device.rightShift != 0
        case .controlLeft: down = raw & Device.leftControl != 0
        case .controlRight: down = raw & Device.rightControl != 0
        case .altLeft: down = raw & Device.leftOption != 0
        case .altRight: down = raw & Device.rightOption != 0
        case .metaLeft: down = raw & Device.leftCommand != 0
        case .metaRight: down = raw & Device.rightCommand != 0
        case .capsLock: down = event.modifierFlags.contains(.capsLock)
        default: return nil
        }
        return KoreKeyEvent(action: down ? .press : .release, key: key, modifiers: modifiers(event.modifierFlags))
    }
}
#endif
