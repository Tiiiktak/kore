#if canImport(CoreText)
import CoreText
import Foundation
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

/// The four font faces of a terminal, sized in device pixels.
///
/// Fonts are created at `pointSize * scale` so glyphs rasterize 1:1 into the
/// atlas and every metric is already in device pixels.
public final class KoreTerminalFont {
    public let pointSize: CGFloat
    public let scale: CGFloat
    public let name: String?
    public let metrics: KoreCellMetrics
    private let faces: [CTFont]

    /// - Parameter name: PostScript or family name. `nil` uses the system
    ///   monospaced font (SF Mono).
    public init(name: String? = nil, pointSize: CGFloat, scale: CGFloat) {
        let pointSize = max(1, pointSize)
        let scale = max(0.5, scale)
        self.pointSize = pointSize
        self.scale = scale
        self.name = name
        let pixelSize = pointSize * scale
        let regular = Self.baseFont(name: name, size: pixelSize, bold: false)
        let bold = Self.baseFont(name: name, size: pixelSize, bold: true)
        faces = [regular, bold, Self.italic(of: regular), Self.italic(of: bold)]
        metrics = Self.measure(regular, scale: Float(scale))
    }

    public func font(for variant: KoreFontVariant) -> CTFont {
        faces[Int(variant.rawValue & 3)]
    }

    /// Cell metrics for a font without building an atlas, so callers can
    /// size a PTY before the view exists.
    public static func metrics(name: String? = nil, pointSize: CGFloat, scale: CGFloat) -> KoreCellMetrics {
        let size = max(1, pointSize) * max(0.5, scale)
        return measure(baseFont(name: name, size: size, bold: false), scale: Float(max(0.5, scale)))
    }

    static func measure(_ font: CTFont, scale: Float) -> KoreCellMetrics {
        let ascent = CTFontGetAscent(font)
        let descent = CTFontGetDescent(font)
        let leading = CTFontGetLeading(font)
        var glyph = CGGlyph()
        var character = UniChar(("M" as Unicode.Scalar).value)
        var advance = CGSize.zero
        if CTFontGetGlyphsForCharacters(font, &character, &glyph, 1) {
            CTFontGetAdvancesForGlyphs(font, .horizontal, &glyph, &advance, 1)
        }
        if advance.width <= 0 { advance.width = CTFontGetSize(font) * 0.6 }

        let cellWidth = max(1, advance.width.rounded())
        let cellHeight = max(1, (ascent + descent + leading).rounded(.up))
        let baseline = ((cellHeight - ascent - descent) / 2 + ascent).rounded()
        let thickness = max(1, CTFontGetUnderlineThickness(font).rounded())
        // CoreText reports the underline position as a negative offset below
        // the baseline. Keep it inside the cell for fonts with tiny descents.
        let underline = min(cellHeight - thickness, (baseline - CTFontGetUnderlinePosition(font)).rounded())
        let xHeight = CTFontGetXHeight(font)
        let strike = (baseline - xHeight / 2 - thickness / 2).rounded()
        return KoreCellMetrics(
            cellWidth: Float(cellWidth), cellHeight: Float(cellHeight), baseline: Float(baseline),
            underlineY: Float(underline), strikethroughY: Float(strike),
            strokeThickness: Float(thickness), scale: scale
        )
    }

    private static func baseFont(name: String?, size: CGFloat, bold: Bool) -> CTFont {
        if let name, !name.isEmpty, let font = namedMonospacedFont(name, size: size) {
            guard bold else { return font }
            return CTFontCreateCopyWithSymbolicTraits(font, size, nil, .traitBold, .traitBold) ?? font
        }
        return systemMonospacedFont(size: size, bold: bold)
    }

    /// The font called `name`, or `nil` when it is not installed or is not
    /// monospaced. `CTFontCreateWithName` silently substitutes another
    /// (usually proportional) font for unknown names, which would break the
    /// cell grid.
    static func namedMonospacedFont(_ name: String, size: CGFloat) -> CTFont? {
        let font = CTFontCreateWithName(name as CFString, size, nil)
        let wanted = name.lowercased()
        let names = [CTFontCopyPostScriptName(font), CTFontCopyFamilyName(font), CTFontCopyFullName(font)]
            .map { ($0 as String).lowercased() }
        guard names.contains(wanted), isMonospaced(font) else { return nil }
        return font
    }

    static func isMonospaced(_ font: CTFont) -> Bool {
        if CTFontGetSymbolicTraits(font).contains(.traitMonoSpace) { return true }
        // Some monospaced fonts do not set the trait; compare advances.
        var characters = "iMW.".utf16.map { $0 }
        var glyphs = [CGGlyph](repeating: 0, count: characters.count)
        guard CTFontGetGlyphsForCharacters(font, &characters, &glyphs, characters.count) else { return false }
        var advances = [CGSize](repeating: .zero, count: glyphs.count)
        CTFontGetAdvancesForGlyphs(font, .horizontal, glyphs, &advances, glyphs.count)
        let widths = advances.map(\.width)
        guard let first = widths.first, first > 0 else { return false }
        return widths.allSatisfy { abs($0 - first) <= first * 0.01 }
    }

    private static func systemMonospacedFont(size: CGFloat, bold: Bool) -> CTFont {
        #if canImport(AppKit)
        return NSFont.monospacedSystemFont(ofSize: size, weight: bold ? .bold : .regular) as CTFont
        #elseif canImport(UIKit)
        return UIFont.monospacedSystemFont(ofSize: size, weight: bold ? .bold : .regular) as CTFont
        #else
        return CTFontCreateWithName("Menlo" as CFString, size, nil)
        #endif
    }

    /// The real italic face when the family has one, otherwise a sheared
    /// copy so SGR 3 is still visible.
    private static func italic(of font: CTFont) -> CTFont {
        if let italic = CTFontCreateCopyWithSymbolicTraits(font, 0, nil, .traitItalic, .traitItalic),
           CTFontGetSymbolicTraits(italic).contains(.traitItalic) {
            return italic
        }
        var shear = CGAffineTransform(a: 1, b: 0, c: 0.2, d: 1, tx: 0, ty: 0)
        return CTFontCreateCopyWithAttributes(font, 0, &shear, nil)
    }
}
#endif
