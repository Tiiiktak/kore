#if canImport(CoreText)
import CoreGraphics
import CoreText
import Foundation

/// CPU-side atlas pixels plus the region that still needs uploading.
public struct KoreAtlasBitmap: Sendable {
    public struct Region: Equatable, Sendable {
        public var x: Int
        public var y: Int
        public var width: Int
        public var height: Int

        func union(_ other: Region) -> Region {
            let minX = min(x, other.x)
            let minY = min(y, other.y)
            let maxX = max(x + width, other.x + other.width)
            let maxY = max(y + height, other.y + other.height)
            return Region(x: minX, y: minY, width: maxX - minX, height: maxY - minY)
        }
    }

    public private(set) var width: Int
    public private(set) var height: Int
    public let bytesPerPixel: Int
    public private(set) var bytes: [UInt8]
    /// Bumped whenever the dimensions change, so the GPU texture is rebuilt.
    public private(set) var generation = 0
    public var dirtyRegion: Region?

    public init(width: Int, height: Int, bytesPerPixel: Int) {
        self.width = width
        self.height = height
        self.bytesPerPixel = bytesPerPixel
        bytes = Array(repeating: 0, count: width * height * bytesPerPixel)
    }

    public var bytesPerRow: Int { width * bytesPerPixel }

    mutating func write(_ pixels: [UInt8], at origin: SIMD2<Int>, width w: Int, height h: Int) {
        let rowBytes = w * bytesPerPixel
        let stride = bytesPerRow
        let pixelBytes = bytesPerPixel
        pixels.withUnsafeBufferPointer { source in
            bytes.withUnsafeMutableBufferPointer { target in
                for row in 0..<h {
                    let dst = (origin.y + row) * stride + origin.x * pixelBytes
                    target.baseAddress!.advanced(by: dst)
                        .update(from: source.baseAddress!.advanced(by: row * rowBytes), count: rowBytes)
                }
            }
        }
        markDirty(Region(x: origin.x, y: origin.y, width: w, height: h))
    }

    mutating func markDirty(_ region: Region) {
        dirtyRegion = dirtyRegion.map { $0.union(region) } ?? region
    }

    mutating func resize(width newWidth: Int, height newHeight: Int) {
        guard newWidth != width || newHeight != height else { return }
        var resized = Array(repeating: UInt8(0), count: newWidth * newHeight * bytesPerPixel)
        let copyRow = min(width, newWidth) * bytesPerPixel
        for row in 0..<min(height, newHeight) {
            let src = row * bytesPerRow
            let dst = row * newWidth * bytesPerPixel
            resized.replaceSubrange(dst..<(dst + copyRow), with: bytes[src..<(src + copyRow)])
        }
        width = newWidth
        height = newHeight
        bytes = resized
        generation += 1
        dirtyRegion = Region(x: 0, y: 0, width: width, height: height)
    }

    mutating func clear() {
        bytes = Array(repeating: 0, count: bytes.count)
        // A new texture keeps frames still in flight sampling the old pixels.
        generation += 1
        dirtyRegion = Region(x: 0, y: 0, width: width, height: height)
    }
}

/// A rasterized cluster before it is placed in an atlas.
public struct KoreRasterizedGlyph: Equatable, Sendable {
    public var width: Int
    public var height: Int
    /// Top-left of the bitmap relative to the top-left of the anchor cell.
    public var offset: SIMD2<Int>
    public var isColor: Bool
    /// One coverage byte per pixel, or premultiplied RGBA for colour glyphs.
    public var pixels: [UInt8]
}

/// Glyph cache backed by two atlases: 8-bit coverage for text and RGBA for
/// colour glyphs (emoji). Glyphs are rasterized the first time they are seen.
public final class KoreGlyphAtlas: KoreGlyphSource {
    /// Coverage atlas edge limit: 4096^2 x 1 byte = 16 MB on the GPU plus
    /// the same again for the CPU copy.
    public static let defaultMaxSize = 4096
    /// Colour atlas edge limit: 2048^2 x 4 bytes = 16 MB plus the CPU copy.
    public static let defaultMaxColorSize = 2048

    public let font: KoreTerminalFont
    /// Largest edge of the coverage atlas. Past it the atlas is emptied
    /// instead of growing.
    public let maxSize: Int
    /// Largest edge of the colour atlas.
    public let maxColorSize: Int
    public private(set) var grayscale: KoreAtlasBitmap
    public private(set) var color: KoreAtlasBitmap
    /// Bumped when the atlas was full at `maxSize` and had to be emptied.
    /// Every cached `KoreGlyphEntry` from before is invalid afterwards.
    public private(set) var resetCount = 0
    public private(set) var rasterizedCount = 0

    private var grayscalePacker: KoreAtlasPacker
    private var colorPacker: KoreAtlasPacker
    private var cache: [KoreGlyphKey: KoreGlyphEntry] = [:]
    /// Keys that draw nothing: whitespace, no ink, or too large to place.
    private var blanks: Set<KoreGlyphKey> = []

    /// The CPU copies are kept because growing an atlas re-uploads its old
    /// contents into a larger texture; the size limits bound both copies.
    public init(font: KoreTerminalFont, initialSize: Int = 1024, maxSize: Int = KoreGlyphAtlas.defaultMaxSize,
                maxColorSize: Int = KoreGlyphAtlas.defaultMaxColorSize) {
        self.font = font
        let initialSize = max(1, initialSize)
        self.maxSize = max(initialSize, maxSize)
        let colorSize = max(1, min(initialSize / 2, maxColorSize))
        self.maxColorSize = max(colorSize, maxColorSize)
        grayscale = KoreAtlasBitmap(width: initialSize, height: initialSize, bytesPerPixel: 1)
        color = KoreAtlasBitmap(width: colorSize, height: colorSize, bytesPerPixel: 4)
        grayscalePacker = KoreAtlasPacker(width: initialSize, height: initialSize)
        colorPacker = KoreAtlasPacker(width: colorSize, height: colorSize)
    }

    public var cachedGlyphCount: Int { cache.count }

    public func glyph(for key: KoreGlyphKey) -> KoreGlyphEntry? {
        if let entry = cache[key] { return entry }
        if blanks.contains(key) { return nil }
        guard let raster = Self.rasterize(key, font: font) else {
            blanks.insert(key)
            return nil
        }
        rasterizedCount += 1
        guard let origin = place(raster) else {
            // Larger than an empty atlas at its size limit: draw nothing
            // rather than emptying the atlas on every lookup.
            blanks.insert(key)
            return nil
        }
        let entry = KoreGlyphEntry(
            atlasOrigin: SIMD2(UInt16(origin.x), UInt16(origin.y)),
            size: SIMD2(UInt16(raster.width), UInt16(raster.height)),
            offset: SIMD2(Int16(clamping: raster.offset.x), Int16(clamping: raster.offset.y)),
            isColor: raster.isColor
        )
        cache[key] = entry
        return entry
    }

    /// The entry for `key` if it is already in the atlas. Never rasterizes,
    /// places or resets.
    public func cachedGlyph(for key: KoreGlyphKey) -> KoreGlyphEntry? {
        cache[key]
    }

    /// Called by the renderer once it has copied the dirty regions to the GPU.
    public func markUploaded() {
        grayscale.dirtyRegion = nil
        color.dirtyRegion = nil
    }

    private func place(_ raster: KoreRasterizedGlyph) -> SIMD2<Int>? {
        let limit = raster.isColor ? maxColorSize : maxSize
        let padding = raster.isColor ? colorPacker.padding : grayscalePacker.padding
        guard raster.width + padding * 2 <= limit, raster.height + padding * 2 <= limit else { return nil }
        var didReset = false
        while true {
            let packed = raster.isColor
                ? colorPacker.insert(width: raster.width, height: raster.height)
                : grayscalePacker.insert(width: raster.width, height: raster.height)
            if let packed {
                if raster.isColor {
                    color.write(raster.pixels, at: packed, width: raster.width, height: raster.height)
                } else {
                    grayscale.write(raster.pixels, at: packed, width: raster.width, height: raster.height)
                }
                return packed
            }
            if grow(isColor: raster.isColor) { continue }
            // Already at the maximum size: start over rather than fail, and
            // let the renderer rebuild every row against the emptied atlas.
            guard !didReset else { return nil }
            reset()
            didReset = true
        }
    }

    private func grow(isColor: Bool) -> Bool {
        if isColor {
            guard color.width < maxColorSize else { return false }
            let size = min(maxColorSize, color.width * 2)
            color.resize(width: size, height: size)
            colorPacker.grow(toWidth: size, height: size)
        } else {
            guard grayscale.width < maxSize else { return false }
            let size = min(maxSize, grayscale.width * 2)
            grayscale.resize(width: size, height: size)
            grayscalePacker.grow(toWidth: size, height: size)
        }
        return true
    }

    private func reset() {
        // `blanks` depends only on the font, so it survives a reset.
        cache.removeAll()
        grayscalePacker.reset()
        colorPacker.reset()
        grayscale.clear()
        color.clear()
        resetCount += 1
    }

    // MARK: Rasterization

    /// Draws `key.text` with CoreText into a bitmap trimmed to its ink.
    /// CoreText performs font fallback (CJK, emoji) and positions combining
    /// marks, so a whole grapheme cluster becomes one atlas entry.
    public static func rasterize(_ key: KoreGlyphKey, font terminalFont: KoreTerminalFont) -> KoreRasterizedGlyph? {
        if key.text.isEmpty || key.text.unicodeScalars.allSatisfy({ $0.properties.isWhitespace }) {
            return nil
        }
        let metrics = terminalFont.metrics
        let font = terminalFont.font(for: key.variant)
        let attributes: [NSAttributedString.Key: Any] = [
            NSAttributedString.Key(kCTFontAttributeName as String): font,
            NSAttributedString.Key(kCTForegroundColorFromContextAttributeName as String): true,
        ]
        let line = CTLineCreateWithAttributedString(NSAttributedString(string: key.text, attributes: attributes))
        let isColor = lineUsesColorGlyphs(line)

        let cellWidth = CGFloat(metrics.cellWidth)
        let cellHeight = CGFloat(metrics.cellHeight)
        let available = cellWidth * CGFloat(max(1, key.span))
        let textWidth = CGFloat(CTLineGetTypographicBounds(line, nil, nil, nil))
        // Fallback glyphs (emoji in particular) can be wider than the cells
        // the terminal gave them; shrink those instead of overlapping.
        let shrink = textWidth > available * 1.05 && textWidth > 0 ? available / textWidth : 1
        let drawnWidth = textWidth * shrink
        let originX = (key.span > 1 || shrink < 1) ? max(0, (available - drawnWidth) / 2) : 0

        // Generous margins keep italic overhang and stacked marks intact.
        let padX = Int(cellHeight.rounded(.up))
        let padY = Int((cellHeight / 2).rounded(.up))
        let canvasWidth = Int(available.rounded(.up)) + padX * 2
        let canvasHeight = Int(cellHeight) + padY * 2
        let bytesPerPixel = isColor ? 4 : 1
        guard let context = makeContext(width: canvasWidth, height: canvasHeight, color: isColor) else { return nil }

        if isColor {
            context.clear(CGRect(x: 0, y: 0, width: canvasWidth, height: canvasHeight))
            // Runs without colour glyphs (text next to an emoji in one
            // cluster) take the context fill colour. The colour atlas is not
            // tinted, so use white, which stays legible on dark themes,
            // instead of the default black.
            context.setFillColor(red: 1, green: 1, blue: 1, alpha: 1)
        } else {
            context.setFillColor(gray: 0, alpha: 1)
            context.fill(CGRect(x: 0, y: 0, width: canvasWidth, height: canvasHeight))
            context.setFillColor(gray: 1, alpha: 1)
        }
        context.setAllowsAntialiasing(true)
        context.setShouldAntialias(true)
        context.setAllowsFontSmoothing(false)
        context.setShouldSmoothFonts(false)
        // CoreGraphics is bottom-up; the baseline sits `cellHeight - baseline`
        // above the bottom of the cell.
        context.translateBy(x: CGFloat(padX) + originX, y: CGFloat(padY) + cellHeight - CGFloat(metrics.baseline))
        if shrink < 1 { context.scaleBy(x: shrink, y: shrink) }
        context.textPosition = .zero
        CTLineDraw(line, context)

        guard let data = context.data else { return nil }
        let rowBytes = context.bytesPerRow
        let source = data.assumingMemoryBound(to: UInt8.self)
        var minX = canvasWidth, minY = canvasHeight, maxX = -1, maxY = -1
        for y in 0..<canvasHeight {
            let row = source.advanced(by: y * rowBytes)
            for x in 0..<canvasWidth {
                let ink = isColor ? row[x * 4 + 3] : row[x]
                if ink != 0 {
                    if x < minX { minX = x }
                    if x > maxX { maxX = x }
                    if y < minY { minY = y }
                    if y > maxY { maxY = y }
                }
            }
        }
        guard maxX >= minX, maxY >= minY else { return nil }
        let width = maxX - minX + 1
        let height = maxY - minY + 1
        var pixels = [UInt8](repeating: 0, count: width * height * bytesPerPixel)
        pixels.withUnsafeMutableBufferPointer { target in
            for y in 0..<height {
                let src = source.advanced(by: (minY + y) * rowBytes + minX * bytesPerPixel)
                target.baseAddress!.advanced(by: y * width * bytesPerPixel).update(from: src, count: width * bytesPerPixel)
            }
        }
        return KoreRasterizedGlyph(
            width: width, height: height,
            offset: SIMD2(minX - padX, minY - padY),
            isColor: isColor, pixels: pixels
        )
    }

    private static func makeContext(width: Int, height: Int, color: Bool) -> CGContext? {
        if color {
            return CGContext(
                data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                space: CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
            )
        }
        return CGContext(
            data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width,
            space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue
        )
    }

    private static func lineUsesColorGlyphs(_ line: CTLine) -> Bool {
        guard let runs = CTLineGetGlyphRuns(line) as? [CTRun] else { return false }
        for run in runs {
            let attributes = CTRunGetAttributes(run) as NSDictionary
            guard let value = attributes[kCTFontAttributeName as String] else { continue }
            let runFont = value as! CTFont
            if CTFontGetSymbolicTraits(runFont).contains(.traitColorGlyphs) { return true }
        }
        return false
    }
}
#endif
