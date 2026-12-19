import SwiftUI

/// Interface style chosen by the user (Rex: `interface.appearance.style`, Glass vs Classic).
public enum KoreAppearanceStyle: String, CaseIterable, Sendable, Codable {
    case glass
    case classic
}

public enum KorePaneDensity: String, CaseIterable, Sendable, Codable {
    case comfortable
    case compact

    // Metric values are Kore proposals; Rex's exact macOS values are unverified
    // (see docs/LIQUID_GLASS_DESIGN.md §3.4).
    public var paneRadius: CGFloat { self == .comfortable ? 14 : 8 }
    public var splitGutter: CGFloat { self == .comfortable ? 6 : 4 }
    public var outerMargin: CGFloat { self == .comfortable ? 8 : 4 }
    public var paneHeaderHeight: CGFloat { self == .comfortable ? 32 : 26 }
    public var terminalPaddingH: CGFloat { self == .comfortable ? 12 : 6 }
    public var terminalPaddingV: CGFloat { self == .comfortable ? 8 : 4 }
    public var floatingHeaderHeight: CGFloat { self == .comfortable ? 28 : 24 }
}

public enum KoreToolbarLayout: String, CaseIterable, Sendable, Codable {
    case verticalLeft, verticalRight, horizontalAbove, horizontalBelow
}

public enum KoreToolbarBehavior: String, CaseIterable, Sendable, Codable {
    case always, onHover, hidden
}

public enum KorePaneHeaderVisibility: String, CaseIterable, Sendable, Codable {
    case always, onHover, hidden
}

public enum KoreAnimationStyle: String, CaseIterable, Sendable, Codable {
    case snappy, natural, off

    /// Returns `nil` (no animation) for `.off` and whenever Reduce Motion is on.
    public func animation(reduceMotion: Bool) -> Animation? {
        guard !reduceMotion else { return nil }
        switch self {
        case .snappy:  return .spring(response: 0.24, dampingFraction: 0.88)
        case .natural: return .spring(response: 0.36, dampingFraction: 0.82)
        case .off:     return nil
        }
    }
}

public enum KoreGlassVariant: Sendable, Equatable {
    case regular
    case clear
    case tinted(Color, interactive: Bool = false)
    case interactive(clear: Bool = false)
    /// Explicitly suppresses glass on this surface (maps to `Glass.identity`).
    case identity
}

/// Whether the running OS has the Liquid Glass APIs (macOS 26.0 / iOS 26.0).
public enum KoreGlassSupport {
    public static var isAvailable: Bool {
        if #available(macOS 26.0, iOS 26.0, *) {
            return true
        } else {
            return false
        }
    }
}

/// Rex's pane material. It is not a separate setting: Interface Style picks it
/// (Glass → "Glass Pane Material", Classic → "Regular Pane Material").
public enum KorePaneMaterial: Sendable, Equatable {
    /// Liquid Glass pane backdrop (`NSGlassEffectView`).
    case glass
    /// Theme-colored layer fill with a hairline border.
    case regular
}

/// Rex's Advanced Appearance window settings (`AppearanceSettingsView`).
/// They belong to the appearance settings, not to a theme.
public struct KoreAdvancedAppearance: Sendable, Equatable, Codable {
    /// 0 = opaque, 1 = fully transparent. Rex's slider range is unverified.
    public var windowTransparency: Double
    /// 0 = no blur, 1 = maximum blur. Rex's slider range is unverified.
    public var backgroundBlur: Double

    public init(windowTransparency: Double = 0, backgroundBlur: Double = 0) {
        self.windowTransparency = min(max(windowTransparency, 0), 1)
        self.backgroundBlur = min(max(backgroundBlur, 0), 1)
    }

    /// Kore's pane glass tint opacity: `clamp(1 - windowTransparency, 0.08, 0.88)`.
    /// This formula is a Kore choice, not a measured Rex value.
    public var paneTintOpacity: Double {
        max(0.08, min(0.88, 1.0 - windowTransparency))
    }

    /// Tint for a Glass Pane Material backdrop.
    public func paneGlassTint(theme: KoreTheme) -> Color {
        theme.paneBackground.opacity(paneTintOpacity)
    }
}

/// The button style `koreGlassButton` applies.
public enum KoreButtonStyleKind: Sendable, Equatable {
    case glass
    case glassProminent
    case bordered
    case borderedProminent
    /// Plain button inside an existing Kore surface, so no second glass or bezel layer is drawn.
    case borderless
}

/// How a single surface is drawn after resolving style, OS support and accessibility.
public enum KoreSurfaceKind: Sendable, Equatable {
    /// No backdrop: `.identity` variant, or already inside a glass surface.
    case none
    /// Official Liquid Glass (`glassEffect` / `NSGlassEffectView`).
    case glass
    /// Classic translucent material (`Material` / `NSVisualEffectView`).
    case material
    /// Opaque theme fill (Reduce Transparency).
    case opaque
}

/// The effective appearance after applying OS support and accessibility settings.
public struct KoreResolvedAppearance: Sendable, Equatable {
    public var style: KoreAppearanceStyle
    /// `true` when Reduce Transparency is on: surfaces use opaque theme fills.
    public var usesOpaqueSurfaces: Bool

    public init(style: KoreAppearanceStyle, usesOpaqueSurfaces: Bool) {
        self.style = style
        self.usesOpaqueSurfaces = usesOpaqueSurfaces
    }

    public var usesGlass: Bool { style == .glass }

    /// - Glass is used only when requested, supported by the OS, and Reduce Transparency is off.
    /// - Reduce Transparency forces Classic with opaque surfaces.
    /// - Glass requested on macOS 15 falls back to Classic.
    public static func resolve(
        requested: KoreAppearanceStyle,
        reduceTransparency: Bool,
        glassAvailable: Bool = KoreGlassSupport.isAvailable
    ) -> KoreResolvedAppearance {
        if reduceTransparency {
            return KoreResolvedAppearance(style: .classic, usesOpaqueSurfaces: true)
        }
        if requested == .glass && glassAvailable {
            return KoreResolvedAppearance(style: .glass, usesOpaqueSurfaces: false)
        }
        return KoreResolvedAppearance(style: .classic, usesOpaqueSurfaces: false)
    }

    /// Glass in Glass style, regular in Classic style and under Reduce Transparency.
    public var paneMaterial: KorePaneMaterial { usesGlass ? .glass : .regular }

    /// `insideGlass` is `koreInsideGlassSurface`: `true` inside any Kore surface.
    public func surfaceKind(for variant: KoreGlassVariant, insideGlass: Bool) -> KoreSurfaceKind {
        if variant == .identity || insideGlass { return .none }
        if usesOpaqueSurfaces { return .opaque }
        return usesGlass ? .glass : .material
    }

    /// Buttons inside a Kore surface never add a second glass layer (docs §5.2).
    public func buttonStyleKind(prominent: Bool, insideGlass: Bool) -> KoreButtonStyleKind {
        if insideGlass { return prominent ? .borderedProminent : .borderless }
        if usesGlass { return prominent ? .glassProminent : .glass }
        return prominent ? .borderedProminent : .bordered
    }
}
