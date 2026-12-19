import SwiftUI

/// Wraps Apple's `GlassEffectContainer` on macOS 26+ / iOS 26+.
/// Falls back to plain layout on macOS 15, in Classic mode, and under Reduce Transparency.
public struct KoreGlassContainer<Content: View>: View {
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    private let spacing: CGFloat?
    private let content: Content

    public init(spacing: CGFloat? = nil, @ViewBuilder content: () -> Content) {
        self.spacing = spacing
        self.content = content()
    }

    public var body: some View {
        let resolved = KoreResolvedAppearance.resolve(requested: style, reduceTransparency: reduceTransparency)
        if resolved.usesGlass, #available(macOS 26.0, iOS 26.0, *) {
            GlassEffectContainer(spacing: spacing) { content }
        } else {
            content
        }
    }
}

private struct KoreGlassSurfaceModifier<S: InsettableShape>: ViewModifier {
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.koreTheme) private var theme
    @Environment(\.koreInsideGlassSurface) private var insideGlass
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorSchemeContrast) private var contrast

    let variant: KoreGlassVariant
    let shape: S
    let classicMaterial: Material

    func body(content: Content) -> some View {
        let resolved = KoreResolvedAppearance.resolve(requested: style, reduceTransparency: reduceTransparency)
        switch resolved.surfaceKind(for: variant, insideGlass: insideGlass) {
        case .none:
            content
        case .opaque:
            // Solid surface with a crisp border when Reduce Transparency is on.
            content
                .environment(\.koreInsideGlassSurface, true)
                .background(theme.cardBackground, in: shape)
                .overlay(
                    shape.strokeBorder(
                        contrast == .increased ? theme.primaryText.opacity(0.45) : theme.divider,
                        lineWidth: contrast == .increased ? 1 : 0.5
                    )
                )
        case .glass:
            if #available(macOS 26.0, iOS 26.0, *) {
                content
                    .environment(\.koreInsideGlassSurface, true)
                    .glassEffect(resolveGlass(), in: shape)
                    .overlay {
                        if contrast == .increased {
                            shape.strokeBorder(theme.primaryText.opacity(0.35), lineWidth: 1)
                        }
                    }
            } else {
                materialSurface(content)
            }
        case .material:
            materialSurface(content)
        }
    }

    /// Classic / macOS 15 fallback.
    private func materialSurface(_ content: Content) -> some View {
        content
            .environment(\.koreInsideGlassSurface, true)
            .background(classicMaterial, in: shape)
            .overlay(
                shape.strokeBorder(
                    contrast == .increased ? theme.primaryText.opacity(0.4) : theme.divider,
                    lineWidth: contrast == .increased ? 1 : 0.5
                )
            )
    }

    @available(macOS 26.0, iOS 26.0, *)
    private func resolveGlass() -> Glass {
        switch variant {
        case .regular:
            return .regular
        case .clear:
            return .clear
        case .tinted(let color, let interactive):
            return Glass.regular.tint(color).interactive(interactive)
        case .interactive(let clear):
            return (clear ? Glass.clear : Glass.regular).interactive()
        case .identity:
            return .identity
        }
    }
}

private struct KoreGlassButtonModifier: ViewModifier {
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.koreInsideGlassSurface) private var insideGlass
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    let tint: Color?
    let prominent: Bool

    @ViewBuilder
    func body(content: Content) -> some View {
        let resolved = KoreResolvedAppearance.resolve(requested: style, reduceTransparency: reduceTransparency)
        switch resolved.buttonStyleKind(prominent: prominent, insideGlass: insideGlass) {
        case .glass:
            if #available(macOS 26.0, iOS 26.0, *) {
                if let tint {
                    // `.glass(_:)` is available from 26.0; `GlassButtonStyle.init(_:)` needs 26.1.
                    content.buttonStyle(.glass(.regular.tint(tint).interactive()))
                } else {
                    content.buttonStyle(.glass)
                }
            } else {
                content.buttonStyle(.bordered).tint(tint)
            }
        case .glassProminent:
            if #available(macOS 26.0, iOS 26.0, *) {
                content.buttonStyle(.glassProminent).tint(tint)
            } else {
                content.buttonStyle(.borderedProminent).tint(tint)
            }
        case .bordered:
            content.buttonStyle(.bordered).tint(tint)
        case .borderedProminent:
            content.buttonStyle(.borderedProminent).tint(tint)
        case .borderless:
            content.buttonStyle(.borderless).tint(tint)
        }
    }
}

public extension View {
    func koreGlassSurface<S: InsettableShape>(
        _ variant: KoreGlassVariant = .regular,
        in shape: S,
        classicFallback: Material = .thinMaterial
    ) -> some View {
        modifier(KoreGlassSurfaceModifier(variant: variant, shape: shape, classicMaterial: classicFallback))
    }

    /// Glass button on macOS 26+ / iOS 26+ in Glass mode; bordered button in Classic mode.
    /// Inside a `koreGlassSurface` it uses `.borderless` (or `.borderedProminent` when prominent),
    /// so it never draws glass over glass.
    func koreGlassButton(tint: Color? = nil, prominent: Bool = false) -> some View {
        modifier(KoreGlassButtonModifier(tint: tint, prominent: prominent))
    }

    @ViewBuilder
    func koreGlassID<ID: Hashable & Sendable>(_ id: ID, in namespace: Namespace.ID) -> some View {
        if #available(macOS 26.0, iOS 26.0, *) {
            self.glassEffectID(id, in: namespace)
        } else {
            self.matchedGeometryEffect(id: id, in: namespace)
        }
    }

    /// Soft scroll edge effect on macOS 26+ / iOS 26+. No-op on macOS 15; callers that need
    /// the Classic fade add their own gradient mask.
    @ViewBuilder
    func koreScrollEdgeSoft(_ edges: Edge.Set) -> some View {
        if #available(macOS 26.0, iOS 26.0, *) {
            self.scrollEdgeEffectStyle(.soft, for: edges)
        } else {
            self
        }
    }

    /// `safeAreaBar` on macOS 26+ / iOS 26+, `safeAreaInset` on macOS 15.
    @ViewBuilder
    func koreSafeAreaBar<Bar: View>(
        edge: VerticalEdge,
        spacing: CGFloat? = nil,
        @ViewBuilder content: () -> Bar
    ) -> some View {
        if #available(macOS 26.0, iOS 26.0, *) {
            self.safeAreaBar(edge: edge, spacing: spacing, content: content)
        } else {
            self.safeAreaInset(edge: edge, spacing: spacing, content: content)
        }
    }
}
