import SwiftUI
import KoreDesign

/// Calm, neutral monochrome ambient backdrop engineered so Apple's
/// `NSGlassEffectView` and SwiftUI `.glassEffect()` navigation controls refract
/// with natural tonal depth and zero distracting color-blob washes across
/// macOS 15+ and iOS 26+.
///
/// - **Dark Mode (Neutral Onyx)**:
///   Deep obsidian base (`#0B0C0F`) with a restrained monochrome graphite tonal
///   mesh (`#15161B` → `#0F1014` → `#0B0C0F`) and whisper-soft upper luminance.
/// - **Light Mode (Neutral Crisp Alabaster)**:
///   Airy monochrome pearl/alabaster gradation (`#FCFCFD` → `#F5F6F8` → `#EEF0F4`)
///   avoiding flat gray while remaining completely neutral behind typography.
/// - **Classic Mode / Reduce Transparency**:
///   Crisp solid neutral canvas with zero gradients or distraction.
struct LuminousGlassBackdrop: View {
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreAppearanceStyle) private var appearanceStyle
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    /// Scales the subtle monochrome tonal sheen (`0.0 ... 1.5`, default `1.0`).
    var intensity: Double = 1.0
    /// Whether the backdrop extends edge-to-edge into safe areas.
    var ignoresSafeArea: Bool = true
    /// Preserved for API compatibility; backdrop stays calmly composed with no distracting motion.
    var ambientDrift: Bool = false

    private var usesSolidCanvas: Bool {
        reduceTransparency || appearanceStyle == .classic
    }

    var body: some View {
        Group {
            if usesSolidCanvas {
                solidCanvas
            } else if colorScheme == .dark {
                onyxDarkCanvas
            } else {
                crispLightCanvas
            }
        }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
        .modifier(SafeAreaExtensionModifier(enabled: ignoresSafeArea))
    }

    // MARK: - Classic / Reduce Transparency Canvas

    private var solidCanvas: some View {
        Group {
            if colorScheme == .dark {
                Color(koreHex: 0x0D0E12)
            } else {
                Color(koreHex: 0xF5F5F7)
            }
        }
    }

    // MARK: - Dark Mode: Calm Neutral Onyx Monochrome

    private var onyxDarkCanvas: some View {
        let clamped = max(0, min(1.5, intensity))
        return ZStack {
            // Deep obsidian anchor (#0B0C0F)
            Color(koreHex: 0x0B0C0F)

            // Calm neutral graphite-to-obsidian monochrome mesh (zero colored blobs)
            MeshGradient(
                width: 3,
                height: 3,
                points: [
                    SIMD2(0.0, 0.0), SIMD2(0.5, 0.0), SIMD2(1.0, 0.0),
                    SIMD2(0.0, 0.5), SIMD2(0.5, 0.48), SIMD2(1.0, 0.5),
                    SIMD2(0.0, 1.0), SIMD2(0.5, 1.0), SIMD2(1.0, 1.0),
                ],
                colors: [
                    Color(koreHex: 0x131418), Color(koreHex: 0x16171C), Color(koreHex: 0x121317),
                    Color(koreHex: 0x0F1014), Color(koreHex: 0x131419), Color(koreHex: 0x0E0F13),
                    Color(koreHex: 0x0B0C0F), Color(koreHex: 0x0C0D10), Color(koreHex: 0x0A0B0E),
                ],
                smoothsColors: true
            )
            .opacity(0.95)

            // Subtle neutral top-edge specular luminance for floating glass toolbars & capsules
            LinearGradient(
                colors: [
                    Color.white.opacity(0.028 * clamped),
                    Color.white.opacity(0.008 * clamped),
                    .clear,
                    Color.black.opacity(0.22),
                ],
                startPoint: .top,
                endPoint: .bottom
            )
        }
    }

    // MARK: - Light Mode: Calm Neutral Alabaster Monochrome

    private var crispLightCanvas: some View {
        let clamped = max(0, min(1.5, intensity))
        return ZStack {
            // Crisp neutral pearl base (#F4F5F7)
            Color(koreHex: 0xF4F5F7)

            // Calm neutral alabaster-to-pearl monochrome mesh (zero colored washes)
            MeshGradient(
                width: 3,
                height: 3,
                points: [
                    SIMD2(0.0, 0.0), SIMD2(0.5, 0.0), SIMD2(1.0, 0.0),
                    SIMD2(0.0, 0.5), SIMD2(0.5, 0.48), SIMD2(1.0, 0.5),
                    SIMD2(0.0, 1.0), SIMD2(0.5, 1.0), SIMD2(1.0, 1.0),
                ],
                colors: [
                    Color(koreHex: 0xF8F9FB), Color(koreHex: 0xFFFFFF), Color(koreHex: 0xF7F8FA),
                    Color(koreHex: 0xF3F4F7), Color(koreHex: 0xFAFAFC), Color(koreHex: 0xF2F3F6),
                    Color(koreHex: 0xEEF0F3), Color(koreHex: 0xF2F3F6), Color(koreHex: 0xECEEF2),
                ],
                smoothsColors: true
            )

            // Subtle crisp white upper luminance for floating glass navigation & controls
            LinearGradient(
                colors: [
                    Color.white.opacity(0.36 * clamped),
                    .clear,
                    Color.black.opacity(0.025 * clamped),
                ],
                startPoint: .top,
                endPoint: .bottom
            )
        }
    }
}

private struct SafeAreaExtensionModifier: ViewModifier {
    let enabled: Bool

    func body(content: Content) -> some View {
        if enabled {
            content.ignoresSafeArea()
        } else {
            content
        }
    }
}

extension View {
    /// Applies a calm, neutral monochrome `LuminousGlassBackdrop` behind this view
    /// so Liquid Glass navigation controls refract with clean depth in Dark and Light modes.
    func koreLuminousGlassBackdrop(
        intensity: Double = 1.0,
        ignoresSafeArea: Bool = true,
        ambientDrift: Bool = false
    ) -> some View {
        background(
            LuminousGlassBackdrop(
                intensity: intensity,
                ignoresSafeArea: ignoresSafeArea,
                ambientDrift: ambientDrift
            )
        )
    }
}
