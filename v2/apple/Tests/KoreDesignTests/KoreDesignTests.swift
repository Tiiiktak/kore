import SwiftUI
import XCTest
@testable import KoreDesign

final class KoreAppearanceResolutionTests: XCTestCase {
    func testGlassRequestedAndAvailableUsesGlass() {
        let r = KoreResolvedAppearance.resolve(requested: .glass, reduceTransparency: false, glassAvailable: true)
        XCTAssertEqual(r, KoreResolvedAppearance(style: .glass, usesOpaqueSurfaces: false))
        XCTAssertEqual(r.surfaceKind(for: .regular, insideGlass: false), .glass)
    }

    func testGlassRequestedOnMacOS15FallsBackToClassic() {
        let r = KoreResolvedAppearance.resolve(requested: .glass, reduceTransparency: false, glassAvailable: false)
        XCTAssertEqual(r.style, .classic)
        XCTAssertFalse(r.usesOpaqueSurfaces)
        XCTAssertEqual(r.surfaceKind(for: .regular, insideGlass: false), .material)
    }

    func testClassicRequestedStaysClassicEvenWhenGlassAvailable() {
        let r = KoreResolvedAppearance.resolve(requested: .classic, reduceTransparency: false, glassAvailable: true)
        XCTAssertEqual(r.style, .classic)
        XCTAssertEqual(r.surfaceKind(for: .clear, insideGlass: false), .material)
    }

    func testReduceTransparencyForcesOpaqueClassic() {
        for requested in KoreAppearanceStyle.allCases {
            for available in [true, false] {
                let r = KoreResolvedAppearance.resolve(
                    requested: requested, reduceTransparency: true, glassAvailable: available)
                XCTAssertEqual(r.style, .classic)
                XCTAssertTrue(r.usesOpaqueSurfaces)
                XCTAssertEqual(r.surfaceKind(for: .regular, insideGlass: false), .opaque)
            }
        }
    }

    func testIdentityAndNestedGlassDrawNoBackdrop() {
        let r = KoreResolvedAppearance.resolve(requested: .glass, reduceTransparency: false, glassAvailable: true)
        XCTAssertEqual(r.surfaceKind(for: .identity, insideGlass: false), .none)
        XCTAssertEqual(r.surfaceKind(for: .interactive(), insideGlass: true), .none)
    }

    func testGlassSupportMatchesRunningOS() {
        let expected = ProcessInfo.processInfo.isOperatingSystemAtLeast(
            OperatingSystemVersion(majorVersion: 26, minorVersion: 0, patchVersion: 0))
        XCTAssertEqual(KoreGlassSupport.isAvailable, expected)
    }
}

final class KoreTokenTests: XCTestCase {
    func testDensityMetrics() {
        XCTAssertEqual(KorePaneDensity.comfortable.paneRadius, 14)
        XCTAssertEqual(KorePaneDensity.compact.paneRadius, 8)
        XCTAssertEqual(KorePaneDensity.comfortable.splitGutter, 6)
        XCTAssertEqual(KorePaneDensity.compact.splitGutter, 4)
        XCTAssertEqual(KorePaneDensity.comfortable.paneHeaderHeight, 32)
        XCTAssertEqual(KorePaneDensity.compact.paneHeaderHeight, 26)
        XCTAssertEqual(KorePaneDensity.comfortable.floatingHeaderHeight, 28)
        XCTAssertEqual(KorePaneDensity.compact.floatingHeaderHeight, 24)
    }

    func testAnimationStyleHonorsReduceMotion() {
        for style in KoreAnimationStyle.allCases {
            XCTAssertNil(style.animation(reduceMotion: true))
        }
        XCTAssertNil(KoreAnimationStyle.off.animation(reduceMotion: false))
        XCTAssertEqual(
            KoreAnimationStyle.snappy.animation(reduceMotion: false),
            .spring(response: 0.24, dampingFraction: 0.88))
        XCTAssertEqual(
            KoreAnimationStyle.natural.animation(reduceMotion: false),
            .spring(response: 0.36, dampingFraction: 0.82))
    }

    func testPaneTintOpacityIsClamped() {
        XCTAssertEqual(KoreTheme.paneTintOpacity(windowTransparency: 0), 0.88, accuracy: 1e-9)
        XCTAssertEqual(KoreTheme.paneTintOpacity(windowTransparency: 0.5), 0.5, accuracy: 1e-9)
        XCTAssertEqual(KoreTheme.paneTintOpacity(windowTransparency: 1), 0.08, accuracy: 1e-9)
    }

    func testPaletteHexValues() {
        XCTAssertEqual(KorePalette.groupedCanvasLight, 0xF2F2F7)
        XCTAssertEqual(KorePalette.terminalDark, 0x0E1117)
        XCTAssertEqual(KorePalette.rowSelectedLight, 0xDCDCE2)
        XCTAssertEqual(KorePalette.accent, 0x007AFF)
        XCTAssertEqual(KorePalette.ctaFill, 0x0066FF)
    }

    func testHexColorConversion() {
        XCTAssertEqual(Color(koreHex: 0x0066FF), Color(.sRGB, red: 0, green: 0x66 / 255.0, blue: 1, opacity: 1))
        XCTAssertEqual(KoreTheme.merinoLight.accent, Color(koreHex: 0x007AFF))
    }

    func testThemeDefaults() {
        XCTAssertFalse(KoreTheme.merinoLight.isDark)
        XCTAssertTrue(KoreTheme.koreDark.isDark)
        XCTAssertEqual(KoreTheme.merinoLight.windowTransparency, 0)
        XCTAssertFalse(KoreTheme.merinoLight.paneGlassMaterial)
    }
}
