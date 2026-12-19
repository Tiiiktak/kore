#if canImport(Metal) && canImport(CoreText)
import CoreGraphics
import Foundation
import Metal

public enum KoreRendererError: Error {
    case noDevice
    case noCommandQueue
    case pipeline(String)
}

/// Draws a `KoreTerminalGrid` with Metal.
///
/// Passes, back to front: cell backgrounds, selection, focused block cursor,
/// glyphs (coverage and colour atlases), decorations, other cursor shapes.
/// All geometry is instanced quads expanded from a 4-vertex triangle strip.
///
/// Thread model: call every method on one thread (the main thread for the
/// platform views). The GPU reads per-frame buffer copies, so up to
/// `maxFramesInFlight` frames can overlap with CPU updates.
public final class KoreMetalRenderer {
    public static let maxFramesInFlight = 3
    public static let colorPixelFormat: MTLPixelFormat = .bgra8Unorm

    public let device: MTLDevice
    public private(set) var font: KoreTerminalFont
    public private(set) var atlas: KoreGlyphAtlas
    public var metrics: KoreCellMetrics { font.metrics }

    public var theme = KoreRenderTheme.standard
    public var selection: KoreGridSelection?
    public var focused = true
    public var blinkOn = true
    /// Grid origin inside the render target, in pixels.
    public var gridOffset: SIMD2<Float> = .zero
    public private(set) var grid: KoreTerminalGrid?

    /// Rows rebuilt by the most recent `update(grid:)`, for tests and diagnostics.
    public private(set) var lastRebuiltRows = IndexSet()
    /// Rows copied to the GPU by the most recent `encode`.
    public private(set) var lastUploadedRows = IndexSet()

    private let queue: MTLCommandQueue
    private let rectPipeline: MTLRenderPipelineState
    private let glyphPipeline: MTLRenderPipelineState
    /// Internal so tests can inspect the CPU-side instances.
    let builder: KoreInstanceBuilder
    private var tracker = KoreRowUploadTracker(bufferCount: KoreMetalRenderer.maxFramesInFlight, rows: 0)
    private var frames: [FrameBuffers] = []
    private var frameIndex = 0
    private let inFlight = DispatchSemaphore(value: KoreMetalRenderer.maxFramesInFlight)
    private var coverageTexture: MTLTexture?
    private var colorTexture: MTLTexture?
    private var coverageGeneration = -1
    private var colorGeneration = -1

    private struct FrameBuffers {
        var backgrounds: MTLBuffer?
        var glyphs: MTLBuffer?
        var decorations: MTLBuffer?
        var overlays: MTLBuffer?
    }

    /// Glyph atlas sizes; tests shrink them to force resets.
    public struct AtlasLimits: Equatable, Sendable {
        public var initialSize: Int
        public var maxSize: Int
        public var maxColorSize: Int

        public init(initialSize: Int = 1024, maxSize: Int = KoreGlyphAtlas.defaultMaxSize,
                    maxColorSize: Int = KoreGlyphAtlas.defaultMaxColorSize) {
            self.initialSize = initialSize
            self.maxSize = maxSize
            self.maxColorSize = maxColorSize
        }
    }

    public let atlasLimits: AtlasLimits

    public init(device: MTLDevice? = nil, fontName: String? = nil, fontSize: CGFloat = 13, scale: CGFloat = 2,
                atlasLimits: AtlasLimits = AtlasLimits()) throws {
        guard let device = device ?? MTLCreateSystemDefaultDevice() else { throw KoreRendererError.noDevice }
        guard let queue = device.makeCommandQueue() else { throw KoreRendererError.noCommandQueue }
        self.device = device
        self.queue = queue
        let library: MTLLibrary
        do {
            library = try device.makeLibrary(source: KoreShaderSource.source, options: nil)
        } catch {
            throw KoreRendererError.pipeline("shader compile failed: \(error)")
        }
        rectPipeline = try Self.makePipeline(device: device, library: library, vertex: "rect_vertex", fragment: "rect_fragment")
        glyphPipeline = try Self.makePipeline(device: device, library: library, vertex: "glyph_vertex", fragment: "glyph_fragment")
        self.atlasLimits = atlasLimits
        font = KoreTerminalFont(name: fontName, pointSize: fontSize, scale: scale)
        atlas = Self.makeAtlas(font: font, limits: atlasLimits)
        builder = KoreInstanceBuilder(metrics: font.metrics)
        frames = Array(repeating: FrameBuffers(), count: Self.maxFramesInFlight)
    }

    public var commandQueue: MTLCommandQueue { queue }

    private static func makeAtlas(font: KoreTerminalFont, limits: AtlasLimits) -> KoreGlyphAtlas {
        KoreGlyphAtlas(font: font, initialSize: limits.initialSize, maxSize: limits.maxSize,
                       maxColorSize: limits.maxColorSize)
    }

    /// Changes font or backing scale. Rebuilds the atlas and every row.
    public func setFont(name: String?, size: CGFloat, scale: CGFloat) {
        guard name != font.name || size != font.pointSize || scale != font.scale else { return }
        font = KoreTerminalFont(name: name, pointSize: size, scale: scale)
        atlas = Self.makeAtlas(font: font, limits: atlasLimits)
        builder.metrics = font.metrics
        coverageGeneration = -1
        colorGeneration = -1
        if let grid {
            rebuildAll(grid)
        }
    }

    /// Hands the renderer a new grid.
    ///
    /// `grid.dirtyRows` is trusted only when the grid comes from the same
    /// source as the previous grid this renderer saw and its generation
    /// directly follows (`KoreTerminalGrid.directlyFollows`). Otherwise, e.g.
    /// when the host skipped intermediate grids or switched to another
    /// session, the renderer diffs every row against the previous grid, so
    /// rows dirtied in a skipped grid are still rebuilt.
    public func update(grid newGrid: KoreTerminalGrid) {
        let previous = grid
        grid = newGrid
        guard let previous, previous.cols == newGrid.cols, previous.rows == newGrid.rows,
              previous.defaultForeground == newGrid.defaultForeground,
              previous.defaultBackground == newGrid.defaultBackground else {
            rebuildAll(newGrid)
            return
        }
        let hint = newGrid.directlyFollows(previous) ? newGrid.dirtyRows : nil
        let dirty = hint ?? KoreGridDiff.changedRows(from: previous, to: newGrid) ?? IndexSet(integersIn: 0..<newGrid.rows)
        rebuild(newGrid, rows: dirty)
    }

    private func rebuildAll(_ grid: KoreTerminalGrid) {
        if builder.cols != grid.cols || builder.rows != grid.rows {
            builder.resize(cols: grid.cols, rows: grid.rows)
            allocateBuffers(cells: grid.cols * grid.rows)
        }
        tracker.markAllDirty(rows: grid.rows)
        rebuild(grid, rows: IndexSet(integersIn: 0..<grid.rows))
    }

    /// Full rebuilds allowed after atlas resets within one update.
    static let maxAtlasRebuilds = 3

    /// `true` when the most recent update needed more glyphs than a full
    /// atlas holds, so some cells were drawn blank.
    public private(set) var lastUpdateDroppedGlyphs = false

    private func rebuild(_ grid: KoreTerminalGrid, rows: IndexSet) {
        var resets = atlas.resetCount
        var rebuilt = builder.build(grid, rows: rows, glyphs: atlas)
        var passes = 0
        // The atlas was emptied mid-build, so glyph coordinates in every row
        // are stale, including rows built earlier in this pass. Rebuild until
        // a whole pass completes without a reset. The bound only matters when
        // one screen needs more glyphs than a full atlas holds.
        while atlas.resetCount != resets, passes < Self.maxAtlasRebuilds {
            resets = atlas.resetCount
            rebuilt = builder.build(grid, rows: nil, glyphs: atlas)
            passes += 1
        }
        lastUpdateDroppedGlyphs = atlas.resetCount != resets
        if lastUpdateDroppedGlyphs {
            // The last pass reset too, so rows built before that reset still
            // point at emptied slots. Rebuild every row against the atlas as
            // it is now, without adding glyphs: cached glyphs are valid and
            // the rest are drawn blank, so no instance keeps stale UVs.
            rebuilt = builder.build(grid, rows: nil, glyphs: FrozenGlyphs(atlas: atlas))
        }
        tracker.markDirty(rebuilt)
        lastRebuiltRows = rebuilt
    }

    /// Looks glyphs up without ever changing the atlas.
    private final class FrozenGlyphs: KoreGlyphSource {
        let atlas: KoreGlyphAtlas
        init(atlas: KoreGlyphAtlas) { self.atlas = atlas }
        func glyph(for key: KoreGlyphKey) -> KoreGlyphEntry? { atlas.cachedGlyph(for: key) }
    }

    private func allocateBuffers(cells: Int) {
        func buffer(_ length: Int) -> MTLBuffer? {
            device.makeBuffer(length: max(16, length), options: .storageModeShared)
        }
        for index in frames.indices {
            frames[index].backgrounds = buffer(cells * MemoryLayout<KoreRectInstance>.stride)
            frames[index].glyphs = buffer(cells * MemoryLayout<KoreGlyphInstance>.stride)
            frames[index].decorations = buffer(cells * KoreInstanceBuilder.decorationsPerCell * MemoryLayout<KoreRectInstance>.stride)
        }
    }

    // MARK: Encoding

    /// Encodes one frame into `commandBuffer`. Blocks while
    /// `maxFramesInFlight` earlier frames are still on the GPU.
    ///
    /// Returns `false` without encoding anything, and without holding a
    /// frame slot, when no render encoder could be created. After it returns
    /// `true` the caller must commit `commandBuffer`: the frame slot is
    /// released by the buffer's completion handler.
    @discardableResult
    public func encode(into commandBuffer: MTLCommandBuffer, pass: MTLRenderPassDescriptor, viewportSize: SIMD2<Float>) -> Bool {
        let background = grid?.defaultBackground ?? KoreANSIStyle.defaultBackground
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].clearColor = MTLClearColor(red: background.red, green: background.green, blue: background.blue, alpha: 1)
        pass.colorAttachments[0].storeAction = .store

        inFlight.wait()
        guard let encoder = commandBuffer.makeRenderCommandEncoder(descriptor: pass) else {
            // Nothing references the slot, so give it back right away.
            inFlight.signal()
            return false
        }
        let semaphore = inFlight
        commandBuffer.addCompletedHandler { _ in semaphore.signal() }
        let slot = frameIndex % Self.maxFramesInFlight
        frameIndex &+= 1

        uploadAtlases()
        uploadRows(slot: slot)
        let overlays = buildOverlays()
        let overlayBuffer = uploadOverlays(overlays.rects, slot: slot)

        var uniforms = KoreRenderUniforms(
            viewportSize: viewportSize,
            cellSize: SIMD2(metrics.cellWidth, metrics.cellHeight),
            gridOffset: gridOffset,
            strokeThickness: metrics.strokeThickness
        )
        if let cell = overlays.cursor.blockCell {
            uniforms.cursorCell = cell
            uniforms.cursorTextColor = overlays.cursor.textColor
            uniforms.flags |= KoreRenderUniforms.cursorBlockFlag
            if overlays.cursor.blockIsWide { uniforms.flags |= KoreRenderUniforms.cursorWideFlag }
        }

        encoder.label = "KoreTerminal"
        encoder.setVertexBytes(&uniforms, length: MemoryLayout<KoreRenderUniforms>.stride, index: 1)
        encoder.setFragmentBytes(&uniforms, length: MemoryLayout<KoreRenderUniforms>.stride, index: 1)

        let cells = builder.cols * builder.rows
        let frame = frames[slot]
        encoder.setRenderPipelineState(rectPipeline)
        if cells > 0, let buffer = frame.backgrounds {
            drawQuads(encoder, buffer: buffer, offset: 0, count: cells)
        }
        if let overlayBuffer {
            drawQuads(encoder, buffer: overlayBuffer, offset: 0, count: overlays.selectionCount + overlays.underlayCount)
        }

        if cells > 0, let buffer = frame.glyphs, let coverageTexture, let colorTexture {
            encoder.setRenderPipelineState(glyphPipeline)
            encoder.setFragmentTexture(coverageTexture, index: 0)
            encoder.setFragmentTexture(colorTexture, index: 1)
            drawQuads(encoder, buffer: buffer, offset: 0, count: cells)
        }

        encoder.setRenderPipelineState(rectPipeline)
        if builder.totalDecorations > 0, let buffer = frame.decorations {
            drawQuads(encoder, buffer: buffer, offset: 0, count: cells * KoreInstanceBuilder.decorationsPerCell)
        }
        if let overlayBuffer, overlays.overlayCount > 0 {
            let first = overlays.selectionCount + overlays.underlayCount
            drawQuads(encoder, buffer: overlayBuffer, offset: first * MemoryLayout<KoreRectInstance>.stride,
                      count: overlays.overlayCount)
        }
        encoder.endEncoding()
        return true
    }

    private func drawQuads(_ encoder: MTLRenderCommandEncoder, buffer: MTLBuffer, offset: Int, count: Int) {
        guard count > 0 else { return }
        encoder.setVertexBuffer(buffer, offset: offset, index: 0)
        encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4, instanceCount: count)
    }

    private func uploadRows(slot: Int) {
        let stale = tracker.takeStaleRows(for: slot)
        lastUploadedRows = stale
        guard !stale.isEmpty, builder.cols > 0 else { return }
        let frame = frames[slot]
        let cols = builder.cols
        let decorationSlots = builder.decorationSlotsPerRow
        for range in stale.rangeView {
            copy(builder.backgrounds, range: (range.lowerBound * cols)..<(range.upperBound * cols), into: frame.backgrounds)
            copy(builder.glyphs, range: (range.lowerBound * cols)..<(range.upperBound * cols), into: frame.glyphs)
            copy(builder.decorations, range: (range.lowerBound * decorationSlots)..<(range.upperBound * decorationSlots),
                 into: frame.decorations)
        }
    }

    private func copy<T>(_ source: [T], range: Range<Int>, into buffer: MTLBuffer?) {
        guard let buffer, !range.isEmpty, range.upperBound <= source.count else { return }
        let stride = MemoryLayout<T>.stride
        guard range.upperBound * stride <= buffer.length else { return }
        source.withUnsafeBytes { bytes in
            (buffer.contents() + range.lowerBound * stride)
                .copyMemory(from: bytes.baseAddress! + range.lowerBound * stride, byteCount: range.count * stride)
        }
    }

    private struct Overlays {
        var rects: [KoreRectInstance]
        var selectionCount: Int
        var underlayCount: Int
        var overlayCount: Int
        var cursor: KoreCursorInstances
    }

    private func buildOverlays() -> Overlays {
        guard let grid else {
            return Overlays(rects: [], selectionCount: 0, underlayCount: 0, overlayCount: 0, cursor: KoreCursorInstances())
        }
        let selected = KoreOverlayBuilder.selection(selection, grid: grid, metrics: metrics, theme: theme)
        let cursor = KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: theme, focused: focused, blinkOn: blinkOn)
        return Overlays(rects: selected + cursor.underlay + cursor.overlay, selectionCount: selected.count,
                        underlayCount: cursor.underlay.count, overlayCount: cursor.overlay.count, cursor: cursor)
    }

    private func uploadOverlays(_ rects: [KoreRectInstance], slot: Int) -> MTLBuffer? {
        guard !rects.isEmpty else { return nil }
        let length = rects.count * MemoryLayout<KoreRectInstance>.stride
        if (frames[slot].overlays?.length ?? 0) < length {
            frames[slot].overlays = device.makeBuffer(length: max(length, 4096), options: .storageModeShared)
        }
        guard let buffer = frames[slot].overlays else { return nil }
        rects.withUnsafeBytes { buffer.contents().copyMemory(from: $0.baseAddress!, byteCount: length) }
        return buffer
    }

    private func uploadAtlases() {
        if coverageGeneration != atlas.grayscale.generation || coverageTexture == nil {
            coverageTexture = makeTexture(atlas.grayscale, format: .r8Unorm)
            coverageGeneration = atlas.grayscale.generation
            replace(coverageTexture, with: atlas.grayscale, region: .init(x: 0, y: 0, width: atlas.grayscale.width, height: atlas.grayscale.height))
        } else if let region = atlas.grayscale.dirtyRegion {
            replace(coverageTexture, with: atlas.grayscale, region: region)
        }
        if colorGeneration != atlas.color.generation || colorTexture == nil {
            colorTexture = makeTexture(atlas.color, format: .rgba8Unorm)
            colorGeneration = atlas.color.generation
            replace(colorTexture, with: atlas.color, region: .init(x: 0, y: 0, width: atlas.color.width, height: atlas.color.height))
        } else if let region = atlas.color.dirtyRegion {
            replace(colorTexture, with: atlas.color, region: region)
        }
        atlas.markUploaded()
    }

    private func makeTexture(_ bitmap: KoreAtlasBitmap, format: MTLPixelFormat) -> MTLTexture? {
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: format, width: bitmap.width,
                                                                  height: bitmap.height, mipmapped: false)
        descriptor.usage = .shaderRead
        descriptor.storageMode = Self.atlasStorageMode(for: device)
        return device.makeTexture(descriptor: descriptor)
    }

    /// Storage for textures filled with `replace(region:)`. Shared textures
    /// need unified memory; discrete GPUs (Intel/AMD Macs) need `.managed`,
    /// which `replace(region:)` keeps in sync with the GPU copy.
    static func atlasStorageMode(for device: MTLDevice) -> MTLStorageMode {
        #if os(macOS)
        return device.hasUnifiedMemory ? .shared : .managed
        #else
        return .shared
        #endif
    }

    private func replace(_ texture: MTLTexture?, with bitmap: KoreAtlasBitmap, region: KoreAtlasBitmap.Region) {
        guard let texture, region.width > 0, region.height > 0 else { return }
        bitmap.bytes.withUnsafeBytes { bytes in
            let start = region.y * bitmap.bytesPerRow + region.x * bitmap.bytesPerPixel
            texture.replace(region: MTLRegionMake2D(region.x, region.y, region.width, region.height), mipmapLevel: 0,
                            withBytes: bytes.baseAddress! + start, bytesPerRow: bitmap.bytesPerRow)
        }
    }

    private static func makePipeline(device: MTLDevice, library: MTLLibrary, vertex: String, fragment: String) throws -> MTLRenderPipelineState {
        let descriptor = MTLRenderPipelineDescriptor()
        descriptor.label = vertex
        descriptor.vertexFunction = library.makeFunction(name: vertex)
        descriptor.fragmentFunction = library.makeFunction(name: fragment)
        let attachment = descriptor.colorAttachments[0]!
        attachment.pixelFormat = colorPixelFormat
        // Shaders output premultiplied alpha.
        attachment.isBlendingEnabled = true
        attachment.rgbBlendOperation = .add
        attachment.alphaBlendOperation = .add
        attachment.sourceRGBBlendFactor = .one
        attachment.sourceAlphaBlendFactor = .one
        attachment.destinationRGBBlendFactor = .oneMinusSourceAlpha
        attachment.destinationAlphaBlendFactor = .oneMinusSourceAlpha
        do {
            return try device.makeRenderPipelineState(descriptor: descriptor)
        } catch {
            throw KoreRendererError.pipeline("\(vertex)/\(fragment): \(error)")
        }
    }
}
#endif
