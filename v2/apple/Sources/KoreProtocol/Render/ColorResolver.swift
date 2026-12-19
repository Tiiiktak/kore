import Foundation

/// Final colours for one cell after applying defaults, inverse and dim.
public struct KoreResolvedCellColors: Equatable, Sendable {
    public var foreground: SIMD4<UInt8>
    public var background: SIMD4<UInt8>
    /// False when the cell shows the terminal's default background, so the
    /// renderer can skip its quad and let the clear colour show through.
    public var hasBackground: Bool
    public var decoration: SIMD4<UInt8>
}

public enum KoreColorResolver {
    /// Dim (SGR 2) blends the foreground halfway toward the background, the
    /// same approach Ghostty and most terminals use for faint text.
    public static let dimFactor = 0.5

    public static func resolve(_ style: KoreANSIStyle,
                               defaultForeground: KoreANSIColor,
                               defaultBackground: KoreANSIColor) -> KoreResolvedCellColors {
        var foreground = style.foreground ?? defaultForeground
        var background = style.background ?? defaultBackground
        var hasBackground = style.background != nil
        if style.inverse {
            swap(&foreground, &background)
            hasBackground = true
        }
        if style.dim {
            foreground = mix(foreground, background, amount: dimFactor)
        }
        let decoration = style.underlineColor ?? foreground
        return KoreResolvedCellColors(
            foreground: rgba(foreground),
            background: rgba(background),
            hasBackground: hasBackground,
            decoration: rgba(decoration)
        )
    }

    public static func mix(_ a: KoreANSIColor, _ b: KoreANSIColor, amount: Double) -> KoreANSIColor {
        KoreANSIColor(
            red: a.red + (b.red - a.red) * amount,
            green: a.green + (b.green - a.green) * amount,
            blue: a.blue + (b.blue - a.blue) * amount
        )
    }

    public static func rgba(_ color: KoreANSIColor, alpha: Double = 1) -> SIMD4<UInt8> {
        SIMD4(channel(color.red), channel(color.green), channel(color.blue), channel(alpha))
    }

    private static func channel(_ value: Double) -> UInt8 {
        guard value.isFinite else { return 0 }
        return UInt8((min(1, max(0, value)) * 255).rounded())
    }
}
