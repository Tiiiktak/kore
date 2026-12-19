import Foundation

/// A mouse button as reported to programs. The wheel "buttons" are the
/// xterm buttons 4-7 (wheel up, down, left, right).
public enum KoreMouseButton: Sendable {
    case left, middle, right, wheelUp, wheelDown, wheelLeft, wheelRight
}

public enum KoreMouseAction: Sendable {
    case press, release, motion
}

/// Keyboard modifiers held during a mouse event. Mouse reports carry shift,
/// option (meta) and control; `command` is accepted but no mouse format
/// encodes it.
public struct KoreMouseModifiers: OptionSet, Sendable {
    public let rawValue: UInt8

    public init(rawValue: UInt8) {
        self.rawValue = rawValue
    }

    public static let shift = KoreMouseModifiers(rawValue: 1 << 0)
    public static let option = KoreMouseModifiers(rawValue: 1 << 1)
    public static let control = KoreMouseModifiers(rawValue: 1 << 2)
    public static let command = KoreMouseModifiers(rawValue: 1 << 3)
}
