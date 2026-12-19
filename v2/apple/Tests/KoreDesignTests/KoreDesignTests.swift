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

    func testPaneMaterialFollowsInterfaceStyle() {
        // Rex: Interface Style Glass = "Glass Pane Material", Classic = "Regular Pane Material".
        let glass = KoreResolvedAppearance.resolve(requested: .glass, reduceTransparency: false, glassAvailable: true)
        XCTAssertEqual(glass.paneMaterial, .glass)
        for (requested, available, reduce) in [
            (KoreAppearanceStyle.classic, true, false),
            (.glass, false, false),
            (.glass, true, true),
        ] {
            let r = KoreResolvedAppearance.resolve(
                requested: requested, reduceTransparency: reduce, glassAvailable: available)
            XCTAssertEqual(r.paneMaterial, .regular, "\(requested) available=\(available) reduce=\(reduce)")
        }
    }

    func testButtonStyleSelection() {
        let glass = KoreResolvedAppearance.resolve(requested: .glass, reduceTransparency: false, glassAvailable: true)
        let classic = KoreResolvedAppearance.resolve(requested: .classic, reduceTransparency: false, glassAvailable: true)
        let opaque = KoreResolvedAppearance.resolve(requested: .glass, reduceTransparency: true, glassAvailable: true)
        XCTAssertEqual(glass.buttonStyleKind(prominent: false, insideGlass: false), .glass)
        XCTAssertEqual(glass.buttonStyleKind(prominent: true, insideGlass: false), .glassProminent)
        XCTAssertEqual(classic.buttonStyleKind(prominent: false, insideGlass: false), .bordered)
        XCTAssertEqual(opaque.buttonStyleKind(prominent: true, insideGlass: false), .borderedProminent)
        // Inside a Kore surface no mode draws glass over glass (docs §5.2).
        for r in [glass, classic, opaque] {
            XCTAssertEqual(r.buttonStyleKind(prominent: false, insideGlass: true), .borderless)
            XCTAssertEqual(r.buttonStyleKind(prominent: true, insideGlass: true), .borderedProminent)
        }
    }

    func testNestedSurfaceDrawsNothingInEveryMode() {
        for reduce in [false, true] {
            for requested in KoreAppearanceStyle.allCases {
                let r = KoreResolvedAppearance.resolve(
                    requested: requested, reduceTransparency: reduce, glassAvailable: true)
                XCTAssertEqual(r.surfaceKind(for: .regular, insideGlass: true), .none)
            }
        }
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
        XCTAssertEqual(KoreAdvancedAppearance(windowTransparency: 0).paneTintOpacity, 0.88, accuracy: 1e-9)
        XCTAssertEqual(KoreAdvancedAppearance(windowTransparency: 0.5).paneTintOpacity, 0.5, accuracy: 1e-9)
        XCTAssertEqual(KoreAdvancedAppearance(windowTransparency: 1).paneTintOpacity, 0.08, accuracy: 1e-9)
    }

    func testAdvancedAppearanceClampsSliderValues() {
        let a = KoreAdvancedAppearance(windowTransparency: 1.7, backgroundBlur: -0.2)
        XCTAssertEqual(a.windowTransparency, 1)
        XCTAssertEqual(a.backgroundBlur, 0)
        XCTAssertEqual(KoreAdvancedAppearance(), KoreAdvancedAppearance(windowTransparency: 0, backgroundBlur: 0))
    }

    #if os(macOS)
    /// Decodes each channel of a `0xRRGGBB` token into sRGB, catching shifted or swapped channels.
    func testHexTokensDecodeToSRGBChannels() throws {
        for hex: UInt32 in [0x0E1117, 0xDCDCE2, 0x007AFF, 0x0066FF, 0xF2F2F7] {
            let c = try XCTUnwrap(NSColor(Color(koreHex: hex)).usingColorSpace(.sRGB))
            XCTAssertEqual(c.redComponent * 255, CGFloat((hex >> 16) & 0xFF), accuracy: 0.01, String(hex, radix: 16))
            XCTAssertEqual(c.greenComponent * 255, CGFloat((hex >> 8) & 0xFF), accuracy: 0.01, String(hex, radix: 16))
            XCTAssertEqual(c.blueComponent * 255, CGFloat(hex & 0xFF), accuracy: 0.01, String(hex, radix: 16))
            XCTAssertEqual(c.alphaComponent, 1)
        }
    }
    #endif

    func testHexColorConversion() {
        XCTAssertEqual(Color(koreHex: 0x0066FF), Color(.sRGB, red: 0, green: 0x66 / 255.0, blue: 1, opacity: 1))
        XCTAssertEqual(KoreTheme.merinoLight.accent, Color(koreHex: 0x007AFF))
    }

    func testThemesUseTheirPaletteTokens() {
        XCTAssertFalse(KoreTheme.merinoLight.isDark)
        XCTAssertTrue(KoreTheme.koreDark.isDark)
        XCTAssertEqual(KoreTheme.merinoLight.canvasBackground, Color(koreHex: KorePalette.groupedCanvasLight))
        XCTAssertEqual(KoreTheme.merinoLight.paneBackground, Color(koreHex: KorePalette.terminalLight))
        XCTAssertEqual(KoreTheme.koreDark.paneBackground, Color(koreHex: KorePalette.terminalDark))
        XCTAssertEqual(KoreTheme.koreDark.rowSelectedBackground, Color(koreHex: KorePalette.rowSelectedDark))
        XCTAssertNotEqual(KoreTheme.merinoLight.paneBackground, KoreTheme.koreDark.paneBackground)
    }
}
