import Foundation
import KoreProtocol

/// Default colors handed to the VT engine. They are installed as the
/// terminal's defaults, so OSC 4/10/11 changes from the program still apply
/// on top of them and reset back to them.
public struct KoreVTTheme: Equatable, Sendable {
    public var foreground: KoreANSIColor
    public var background: KoreANSIColor
    public var cursor: KoreANSIColor?
    /// Overrides for the start of the 256-color palette. Entries past the end
    /// of this array keep libghostty's default (xterm cube and gray ramp).
    public var palette: [KoreANSIColor]

    public init(foreground: KoreANSIColor, background: KoreANSIColor, cursor: KoreANSIColor? = nil, palette: [KoreANSIColor] = []) {
        self.foreground = foreground
        self.background = background
        self.cursor = cursor
        self.palette = palette
    }

    /// Matches the `KoreTerminalGrid` defaults and the 16 colors that
    /// `KoreANSIParser` uses, so both render paths look the same.
    public static let kore = KoreVTTheme(
        foreground: KoreANSIColor(red: 0.85, green: 0.86, blue: 0.88),
        background: KoreANSIColor(red: 0.04, green: 0.045, blue: 0.055),
        palette: [
            KoreANSIColor(red: 0.11, green: 0.12, blue: 0.14),
            KoreANSIColor(red: 0.78, green: 0.20, blue: 0.20),
            KoreANSIColor(red: 0.24, green: 0.72, blue: 0.36),
            KoreANSIColor(red: 0.82, green: 0.68, blue: 0.22),
            KoreANSIColor(red: 0.28, green: 0.50, blue: 0.86),
            KoreANSIColor(red: 0.72, green: 0.34, blue: 0.78),
            KoreANSIColor(red: 0.20, green: 0.70, blue: 0.76),
            KoreANSIColor(red: 0.80, green: 0.82, blue: 0.84),
            KoreANSIColor(red: 0.40, green: 0.43, blue: 0.47),
            KoreANSIColor(red: 0.96, green: 0.38, blue: 0.38),
            KoreANSIColor(red: 0.44, green: 0.88, blue: 0.52),
            KoreANSIColor(red: 0.96, green: 0.84, blue: 0.42),
            KoreANSIColor(red: 0.48, green: 0.67, blue: 0.98),
            KoreANSIColor(red: 0.88, green: 0.55, blue: 0.92),
            KoreANSIColor(red: 0.42, green: 0.86, blue: 0.90),
            KoreANSIColor(red: 0.98, green: 0.98, blue: 0.98),
        ]
    )
}
