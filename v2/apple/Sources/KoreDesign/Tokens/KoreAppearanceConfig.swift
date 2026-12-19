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

    public func surfaceKind(for variant: KoreGlassVariant, insideGlass: Bool) -> KoreSurfaceKind {
        if variant == .identity || insideGlass { return .none }
        if usesOpaqueSurfaces { return .opaque }
        return usesGlass ? .glass : .material
    }
}
