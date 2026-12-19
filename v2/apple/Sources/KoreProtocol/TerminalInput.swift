import Foundation

public enum KoreTerminalMode {
    public static let altScreen: UInt32 = 1 << 0
    public static let cursorVisible: UInt32 = 1 << 1
    public static let mouseAny: UInt32 = 1 << 2
    public static let bracketedPaste: UInt32 = 1 << 3
    public static let appCursorKeys: UInt32 = 1 << 4
    public static let focusEvents: UInt32 = 1 << 5
    public static let syncOutput: UInt32 = 1 << 6
    public static let canonicalEcho: UInt32 = 1 << 7
    public static let mouseSGR: UInt32 = 1 << 8
    public static let autoWrap: UInt32 = 1 << 9
    public static let kittyKeyboard: UInt32 = 1 << 10
}

/// Terminal input encoding helpers shared by the macOS and iOS bridges.
public enum KoreTerminalInput {
    /// Encode a key event into the byte sequence expected by a PTY.
    ///
    /// `applicationCursorKeys` selects SS3-style arrows used by full-screen
    /// applications. The initial client default is the normal CSI cursor mode.
    public static func key(
        _ key: KoreTerminalKey,
        control: Bool = false,
        option: Bool = false,
        applicationCursorKeys: Bool = false
    ) -> Data {
        if let character = key.character, control || option {
            if control, let byte = Self.controlByte(for: character) {
                return Data([byte])
            }
            return Data(String(character).utf8)
        }

        let sequence: String
        switch key {
        case .character(let value):
            sequence = value
        case .escape:
            sequence = "\u{1B}"
        case .tab:
            sequence = "\t"
        case .backspace:
            sequence = "\u{7F}"
        case .enter:
            sequence = "\r"
        case .arrowUp:
            sequence = applicationCursorKeys ? "\u{1B}OA" : "\u{1B}[A"
        case .arrowDown:
            sequence = applicationCursorKeys ? "\u{1B}OB" : "\u{1B}[B"
        case .arrowRight:
            sequence = applicationCursorKeys ? "\u{1B}OC" : "\u{1B}[C"
        case .arrowLeft:
            sequence = applicationCursorKeys ? "\u{1B}OD" : "\u{1B}[D"
        case .home:
            sequence = applicationCursorKeys ? "\u{1B}OH" : "\u{1B}[H"
        case .end:
            sequence = applicationCursorKeys ? "\u{1B}OF" : "\u{1B}[F"
        case .pageUp:
            sequence = "\u{1B}[5~"
        case .pageDown:
            sequence = "\u{1B}[6~"
        case .deleteForward:
            sequence = "\u{1B}[3~"
        case .insert:
            sequence = "\u{1B}[2~"
        case .f1: sequence = "\u{1B}OP"
        case .f2: sequence = "\u{1B}OQ"
        case .f3: sequence = "\u{1B}OR"
        case .f4: sequence = "\u{1B}OS"
        case .f5: sequence = "\u{1B}[15~"
        case .f6: sequence = "\u{1B}[17~"
        case .f7: sequence = "\u{1B}[18~"
        case .f8: sequence = "\u{1B}[19~"
        case .f9: sequence = "\u{1B}[20~"
        case .f10: sequence = "\u{1B}[21~"
        case .f11: sequence = "\u{1B}[23~"
        case .f12: sequence = "\u{1B}[24~"
        }
        return Data(sequence.utf8)
    }

    private static func controlByte(for character: String) -> UInt8? {
        guard let scalar = character.lowercased().unicodeScalars.first,
              character.unicodeScalars.count == 1 else { return nil }
        switch scalar.value {
        case 0x40...0x5F:
            return UInt8(scalar.value - 0x40)
        case 0x61...0x7A:
            return UInt8(scalar.value - 0x60)
        case 0x20:
            return 0
        case 0x3F:
            return 0x7F
        default:
            return nil
        }
    }

    /// Encode an SGR mouse event (mode 1006). Button values follow the xterm
    /// protocol: 0 left, 1 middle, 2 right, 64 wheel up, 65 wheel down.
    public static func mouse(
        button: Int,
        x: Int,
        y: Int,
        pressed: Bool,
        modifiers: Int = 0,
        sgr: Bool = true
    ) -> Data {
        let encodedButton = button | modifiers
        if sgr {
            let final = pressed ? "M" : "m"
            return Data("\u{1B}[<\(encodedButton);\(max(1, x));\(max(1, y))\(final)".utf8)
        }
        let cb = UInt8(clamping: max(0, min(255, encodedButton + 32)))
        let cx = UInt8(clamping: max(1, min(255, x + 32)))
        let cy = UInt8(clamping: max(1, min(255, y + 32)))
        return Data([0x1B, 0x5B, 0x4D, cb, cx, cy])
    }

    /// Clipboard text for the PTY with Ghostty's paste rules
    /// (`ghostty_paste_encode`, which `KoreTerminalPaste` calls where
    /// libghostty-vt is linked): ESC, NUL, DEL and the C0 controls the tty
    /// line discipline acts on become spaces, so a paste cannot end the
    /// bracket early (`ESC [ 201 ~`) or inject sequences and signals. With
    /// bracketed paste (mode 2004) the text is framed by `ESC [ 200 ~` and
    /// `ESC [ 201 ~`; without it LF becomes CR, as the Enter key sends.
    public static func paste(_ text: String, bracketed: Bool) -> Data {
        var data = Data()
        data.reserveCapacity(text.utf8.count + 12)
        if bracketed { data.append(contentsOf: pasteStart) }
        for byte in text.utf8 {
            if byte == 0x0A {
                data.append(bracketed ? 0x0A : 0x0D)
            } else if pasteStrippedBytes.contains(byte) {
                data.append(0x20)
            } else {
                data.append(byte)
            }
        }
        if bracketed { data.append(contentsOf: pasteEnd) }
        return data
    }

    /// `ESC [ 200 ~` and `ESC [ 201 ~`.
    public static let pasteStart: [UInt8] = Array("\u{1B}[200~".utf8)
    public static let pasteEnd: [UInt8] = Array("\u{1B}[201~".utf8)
    /// Bytes a paste replaces with a space (the set `ghostty_paste_encode` uses).
    public static let pasteStrippedBytes: Set<UInt8> = [0x00, 0x03, 0x04, 0x05, 0x08, 0x0F, 0x11, 0x12, 0x13,
                                                        0x15, 0x16, 0x17, 0x1A, 0x1B, 0x1C, 0x7F]

    /// Focus-in and focus-out notifications for terminals with mode 1004.
    public static func focus(_ focused: Bool) -> Data {
        Data(focused ? [0x1B, 0x5B, 0x49] : [0x1B, 0x5B, 0x4F])
    }
}

public enum KoreTerminalKey: Equatable, Sendable {
    case character(String)
    case escape
    case tab
    case backspace
    case enter
    case arrowUp
    case arrowDown
    case arrowRight
    case arrowLeft
    case home
    case end
    case pageUp
    case pageDown
    case deleteForward
    case insert
    case f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12

    var character: String? {
        if case let .character(value) = self { return value }
        return nil
    }
}
