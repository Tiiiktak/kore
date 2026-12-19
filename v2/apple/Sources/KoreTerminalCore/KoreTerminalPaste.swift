import Foundation
import KoreProtocol
#if !(targetEnvironment(simulator) && arch(x86_64))
import GhosttyVt
#endif

/// Encodes clipboard text for a PTY the way Ghostty does
/// (`ghostty_paste_encode`):
/// - ESC, NUL, DEL and the C0 controls a tty's line discipline acts on
///   (^C ^D ^E ^H ^O ^Q ^R ^S ^U ^V ^W ^Z ^\) become spaces, so pasted
///   text cannot end a bracketed paste early (`ESC [ 201 ~`), start an
///   escape sequence, or signal and edit the line;
/// - with bracketed paste (mode 2004) the text is framed by `ESC [ 200 ~`
///   and `ESC [ 201 ~`;
/// - without it, LF becomes CR, which is what the Enter key sends.
///
/// Text typed through an input method is not a paste; send it as plain
/// UTF-8 (Ghostty's `GHOSTTY_PASTE_SOURCE_TEXT`).
public enum KoreTerminalPaste {
    public static func encode(_ text: String, bracketed: Bool) -> Data {
        var bytes = Array(text.utf8)
        #if !(targetEnvironment(simulator) && arch(x86_64))
        var needed = 0
        let sized = bytes.withUnsafeMutableBufferPointer { data in
            data.withMemoryRebound(to: CChar.self) {
                ghostty_paste_encode($0.baseAddress, $0.count, bracketed, nil, 0, &needed)
            }
        }
        if sized == GHOSTTY_SUCCESS, needed == 0 { return Data() }
        guard sized == GHOSTTY_OUT_OF_SPACE else { return fallback(bytes, bracketed: bracketed) }
        var output = [UInt8](repeating: 0, count: needed)
        var written = 0
        let result = bytes.withUnsafeMutableBufferPointer { data in
            data.withMemoryRebound(to: CChar.self) { input in
                output.withUnsafeMutableBufferPointer {
                    ghostty_paste_encode(input.baseAddress, input.count, bracketed, $0.baseAddress, $0.count, &written)
                }
            }
        }
        guard result == GHOSTTY_SUCCESS else { return fallback(Array(text.utf8), bracketed: bracketed) }
        return Data(output.prefix(written))
        #else
        return fallback(bytes, bracketed: bracketed)
        #endif
    }

    /// Whether pasting `text` without confirmation is safe by Ghostty's
    /// conservative rule: no line break (it would run a command on an
    /// unbracketed paste) and no bracketed-paste end marker.
    public static func isSafe(_ text: String) -> Bool {
        #if !(targetEnvironment(simulator) && arch(x86_64))
        let bytes = Array(text.utf8)
        return bytes.withUnsafeBufferPointer {
            $0.withMemoryRebound(to: CChar.self) { ghostty_paste_is_safe($0.baseAddress, $0.count) }
        }
        #else
        return !text.contains("\n") && !text.contains("\r") && !text.contains("\u{1B}[201~")
        #endif
    }

    /// Whether a paste should be confirmed before it is sent, as Ghostty
    /// and Rex ask ("Paste Unsafe Text?"): a line break without bracketed
    /// paste would run a command at once; the bracketed-paste end marker
    /// could close the bracket early; and control characters (which the
    /// encoder blanks) mean the text is not what it looks like.
    public static func needsConfirmation(_ text: String, bracketed: Bool) -> Bool {
        if text.contains("\u{1B}[201~") { return true }
        if !bracketed, text.contains(where: { $0 == "\n" || $0 == "\r" || $0 == "\r\n" }) { return true }
        return text.utf8.contains { KoreTerminalInput.pasteStrippedBytes.contains($0) }
    }

    /// The same rules in Swift (`KoreTerminalInput.paste`), for builds
    /// without libghostty-vt.
    static func fallback(_ input: [UInt8], bracketed: Bool) -> Data {
        KoreTerminalInput.paste(String(decoding: input, as: UTF8.self), bracketed: bracketed)
    }
}
