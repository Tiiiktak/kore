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
/// glyphs (coverage and colour atlases), decorations, other cursor shapes,
/// then the IME preedit (backgrounds, glyphs, underline and caret) over
/// everything, replacing the cursor while it is shown. All geometry is
/// instanced quads expanded from a 4-vertex triangle strip.
///
/// Thread model: call every method on one thread (the main thread for the
/// platform views). The GPU reads per-frame instance buffers and staged
/// atlas copies, never memory the CPU is still writing, so up to
/// `maxFramesInFlight` frames can overlap with CPU updates.
public final class KoreMetalRenderer {
    public static let maxFramesInFlight = 3
    public static let colorPixelFormat: MTLPixelFormat = .bgra8Unorm

    public let device: MTLDevice
    public private(set) var font: KoreTerminalFont
    public private(set) var atlas: KoreGlyphAtlas
    public var metrics: KoreCellMetrics { font.metrics }

    public var theme = KoreRenderTheme.standard
    /// When true (the default) every frame is cleared to the grid's default
    /// background at full opacity. When false the default background is
    /// drawn with `theme.backgroundOpacity` (0 = clear) so content behind a
    /// non-opaque layer shows through; cells with an explicit background,
    /// glyphs, selection and cursor still draw as usual. The output is
    /// premultiplied alpha, as a non-opaque `CAMetalLayer` expects.
    public var isOpaque = true
    /// Alpha the default background is cleared with: 1 when `isOpaque`,
    /// otherwise `theme.backgroundOpacity` clamped to 0...1.
    public var clearAlpha: Double {
        guard !isOpaque else { return 1 }
        let alpha = theme.backgroundOpacity
        return alpha.isFinite ? min(1, max(0, alpha)) : 0
    }
    public var selection: KoreGridSelection?
    public var hoveredLink: KoreHoveredLink?
    public var findHighlights: [KoreFindHighlight] = []
    public var focused = true
    public var blinkOn = true
    /// Grid origin inside the render target, in pixels.
    public var gridOffset: SIMD2<Float> = .zero
    public private(set) var grid: KoreTerminalGrid?
    /// IME marked text drawn over the grid at the cursor. It is never
    /// written into the grid, so changing it rebuilds no rows.
    public private(set) var preedit: KorePreedit?

    /// Shows IME marked text at a grid cell; empty `text` clears it.
    /// Setting the current value again is a no-op.
    public func setPreedit(text: String, cursorCol: Int, cursorRow: Int, caret: Int? = nil) {
        guard !text.isEmpty else {
            clearPreedit()
            return
        }
        let next = KorePreedit(text: text, cursorCol: cursorCol, cursorRow: cursorRow, caret: caret)
        if next != preedit { preedit = next }
    }

    public func clearPreedit() {
        if preedit != nil { preedit = nil }
    }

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
    /// Internal so tests can check the storage mode.
    private(set) var coverageTexture: MTLTexture?
    private(set) var colorTexture: MTLTexture?
    private var coverageGeneration = -1
    private var colorGeneration = -1

    private struct FrameBuffers {
        var backgrounds: MTLBuffer?
        var glyphs: MTLBuffer?
        var decorations: MTLBuffer?
        var overlays: MTLBuffer?
        var preeditGlyphs: MTLBuffer?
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
    /// Atlas rebuilds caused by `setFont`, for tests.
    public private(set) var fontChangeCount = 0

    public func setFont(name: String?, size: CGFloat, scale: CGFloat) {
        guard name != font.name || size != font.pointSize || scale != font.scale else { return }
        fontChangeCount += 1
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
    public func update(grid incoming: KoreTerminalGrid) {
        var newGrid = incoming
        // Row diffs and overlays index `cells` directly; pad a short array
        // with blanks and drop extra cells so a malformed grid cannot trap.
        let expected = newGrid.cols * newGrid.rows
        if newGrid.cells.count != expected {
            if newGrid.cells.count < expected {
                newGrid.cells.append(contentsOf: repeatElement(.blank, count: expected - newGrid.cells.count))
            } else {
                newGrid.cells.removeLast(newGrid.cells.count - expected)
            }
        }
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

    /// Forgets the grid: later frames draw only the background, and the
    /// next `update(grid:)` rebuilds every row.
    public func clearGrid() {
        grid = nil
        builder.resize(cols: 0, rows: 0)
        tracker.markAllDirty(rows: 0)
        lastRebuiltRows = IndexSet()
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
    /// `commandBuffer` must come from `commandQueue`. New atlas texels are
    /// copied into the `.private` atlas textures by a blit at the start of
    /// this command buffer; because every frame uses the same queue, Metal
    /// orders that copy after earlier frames' reads of the textures, and
    /// the CPU only ever writes staging buffers that no queued frame uses.
    ///
    /// Returns `false` without holding a frame slot, and without marking any
    /// atlas pixels as uploaded, when no blit or render encoder could be
    /// created; the caller then discards `commandBuffer`. After it returns
    /// `true` the caller must commit `commandBuffer`: the frame slot is
    /// released by the buffer's completion handler.
    @discardableResult
    public func encode(into commandBuffer: MTLCommandBuffer, pass: MTLRenderPassDescriptor, viewportSize: SIMD2<Float>) -> Bool {
        let background = grid?.defaultBackground ?? KoreANSIStyle.defaultBackground
        pass.colorAttachments[0].loadAction = .clear
        // Premultiplied, like everything the shaders blend over it. Default-
        // background cells draw no quad, so this alpha is theirs too.
        let alpha = clearAlpha
        pass.colorAttachments[0].clearColor = MTLClearColor(red: background.red * alpha, green: background.green * alpha,
                                                            blue: background.blue * alpha, alpha: alpha)
        pass.colorAttachments[0].storeAction = .store

        // The vertex shaders divide by the viewport size.
        guard viewportSize.x > 0, viewportSize.y > 0, viewportSize.x.isFinite, viewportSize.y.isFinite else {
            return false
        }
        inFlight.wait()
        // Before planning the upload, so new preedit glyphs ship this frame.
        let preeditInstances = resolvePreedit()
        guard let upload = planAtlasUpload(), encodeAtlasUpload(upload, into: commandBuffer),
              let encoder = commandBuffer.makeRenderCommandEncoder(descriptor: pass) else {
            // Nothing references the slot, so give it back right away. The
            // upload was not committed, so the next frame plans it again.
            inFlight.signal()
            return false
        }
        let semaphore = inFlight
        // Holding the staging buffers here keeps them alive until the GPU
        // has copied them, even for a command buffer with unretained
        // references.
        let staging = upload.copies.map(\.buffer)
        commandBuffer.addCompletedHandler { _ in
            withExtendedLifetime(staging) { _ = semaphore.signal() }
        }
        let slot = frameIndex % Self.maxFramesInFlight
        frameIndex &+= 1

        commitAtlasUpload(upload)
        uploadRows(slot: slot)
        let overlays = buildOverlays(preedit: preeditInstances)
        let overlayBuffer = uploadOverlays(overlays.rects, slot: slot)
        let preeditGlyphBuffer = uploadPreeditGlyphs(preeditInstances.glyphs, slot: slot)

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
        let rectStride = MemoryLayout<KoreRectInstance>.stride
        var first = overlays.selectionCount + overlays.underlayCount
        if let overlayBuffer, overlays.overlayCount > 0 {
            drawQuads(encoder, buffer: overlayBuffer, offset: first * rectStride, count: overlays.overlayCount)
        }
        first += overlays.overlayCount

        // The preedit covers the grid: its opaque backgrounds hide every
        // grid pass below, then its glyphs, then underline and caret.
        if let overlayBuffer, overlays.preeditBackgroundCount > 0 {
            drawQuads(encoder, buffer: overlayBuffer, offset: first * rectStride, count: overlays.preeditBackgroundCount)
        }
        first += overlays.preeditBackgroundCount
        if let preeditGlyphBuffer, let coverageTexture, let colorTexture {
            encoder.setRenderPipelineState(glyphPipeline)
            encoder.setFragmentTexture(coverageTexture, index: 0)
            encoder.setFragmentTexture(colorTexture, index: 1)
            drawQuads(encoder, buffer: preeditGlyphBuffer, offset: 0, count: preeditInstances.glyphs.count)
            encoder.setRenderPipelineState(rectPipeline)
        }
        if let overlayBuffer, overlays.preeditDecorationCount > 0 {
            drawQuads(encoder, buffer: overlayBuffer, offset: first * rectStride, count: overlays.preeditDecorationCount)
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
        var preeditBackgroundCount = 0
        var preeditDecorationCount = 0
        var cursor: KoreCursorInstances
    }

    /// Rect layout: findHighlights + selection, cursor underlay,
    /// hoveredLink + cursor overlay, preedit backgrounds, preedit decorations.
    private func buildOverlays(preedit: KorePreeditInstances) -> Overlays {
        guard let grid else {
            return Overlays(rects: [], selectionCount: 0, underlayCount: 0, overlayCount: 0, cursor: KoreCursorInstances())
        }
        let findRects = KoreOverlayBuilder.findHighlights(findHighlights, grid: grid, metrics: metrics, theme: theme)
        let selected = KoreOverlayBuilder.selection(selection, grid: grid, metrics: metrics, theme: theme)
        let linkUnderline = KoreOverlayBuilder.hoveredLink(hoveredLink, grid: grid, metrics: metrics, theme: theme)
        // A shown preedit draws its own caret instead of the cursor.
        let cursor = preedit.isEmpty
            ? KoreOverlayBuilder.cursor(for: grid, metrics: metrics, theme: theme, focused: focused, blinkOn: blinkOn)
            : KoreCursorInstances()
        let underSelection = findRects + selected
        let overDecor = linkUnderline + cursor.overlay
        return Overlays(rects: underSelection + cursor.underlay + overDecor + preedit.backgrounds + preedit.decorations,
                        selectionCount: underSelection.count, underlayCount: cursor.underlay.count,
                        overlayCount: overDecor.count, preeditBackgroundCount: preedit.backgrounds.count,
                        preeditDecorationCount: preedit.decorations.count, cursor: cursor)
    }

    /// Builds the preedit instances, adding its glyphs to the atlas. When
    /// that resets the atlas, every grid row points at emptied slots, so
    /// the grid is rebuilt and the preedit resolved again, until a pass
    /// completes without a reset. If the bound is hit, grid and preedit
    /// are built from the atlas as it is without adding glyphs, so no
    /// instance keeps stale coordinates.
    private func resolvePreedit() -> KorePreeditInstances {
        guard let grid, let preedit else { return KorePreeditInstances() }
        var resets = atlas.resetCount
        var result = KoreOverlayBuilder.preedit(preedit, grid: grid, metrics: metrics, theme: theme, glyphs: atlas)
        var passes = 0
        while atlas.resetCount != resets, passes < Self.maxAtlasRebuilds {
            rebuild(grid, rows: IndexSet(integersIn: 0..<grid.rows))
            resets = atlas.resetCount
            result = KoreOverlayBuilder.preedit(preedit, grid: grid, metrics: metrics, theme: theme, glyphs: atlas)
            passes += 1
        }
        if atlas.resetCount != resets {
            let frozen = FrozenGlyphs(atlas: atlas)
            let rebuilt = builder.build(grid, rows: nil, glyphs: frozen)
            tracker.markDirty(rebuilt)
            lastRebuiltRows = rebuilt
            lastUpdateDroppedGlyphs = true
            result = KoreOverlayBuilder.preedit(preedit, grid: grid, metrics: metrics, theme: theme, glyphs: frozen)
        }
        return result
    }

    private func uploadPreeditGlyphs(_ glyphs: [KoreGlyphInstance], slot: Int) -> MTLBuffer? {
        guard !glyphs.isEmpty else { return nil }
        let length = glyphs.count * MemoryLayout<KoreGlyphInstance>.stride
        if (frames[slot].preeditGlyphs?.length ?? 0) < length {
            frames[slot].preeditGlyphs = device.makeBuffer(length: max(length, 1024), options: .storageModeShared)
        }
        guard let buffer = frames[slot].preeditGlyphs else { return nil }
        glyphs.withUnsafeBytes { buffer.contents().copyMemory(from: $0.baseAddress!, byteCount: length) }
        return buffer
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

    // MARK: Atlas upload

    /// One rectangle of atlas pixels on its way to a texture.
    private struct AtlasCopy {
        var buffer: MTLBuffer
        var bytesPerRow: Int
        var region: KoreAtlasBitmap.Region
        var texture: MTLTexture
    }

    /// Atlas textures and copies for one frame. Nothing is applied to the
    /// renderer until `commitAtlasUpload`.
    private struct AtlasUpload {
        var coverage: MTLTexture?
        var color: MTLTexture?
        var coverageGeneration: Int
        var colorGeneration: Int
        var copies: [AtlasCopy] = []
    }

    /// Bytes staged for the atlases by the most recent `encode`, for tests.
    public private(set) var lastAtlasUploadBytes = 0

    /// `nil` when a staging buffer could not be allocated.
    private func planAtlasUpload() -> AtlasUpload? {
        guard let coverage = plan(atlas.grayscale, texture: coverageTexture, generation: coverageGeneration, format: .r8Unorm),
              let color = plan(atlas.color, texture: colorTexture, generation: colorGeneration, format: .rgba8Unorm)
        else { return nil }
        return AtlasUpload(coverage: coverage.texture, color: color.texture,
                           coverageGeneration: coverage.generation, colorGeneration: color.generation,
                           copies: [coverage.copy, color.copy].compactMap { $0 })
    }

    private func plan(_ bitmap: KoreAtlasBitmap, texture current: MTLTexture?, generation currentGeneration: Int,
                      format: MTLPixelFormat) -> (texture: MTLTexture?, generation: Int, copy: AtlasCopy?)? {
        var texture = current
        var region = bitmap.dirtyRegion
        if currentGeneration != bitmap.generation || texture == nil {
            // A new size or a reset: frames in flight keep sampling the old
            // texture, the new one starts from the whole bitmap.
            texture = makeTexture(bitmap, format: format)
            region = KoreAtlasBitmap.Region(x: 0, y: 0, width: bitmap.width, height: bitmap.height)
        }
        guard let target = texture, let region, region.width > 0, region.height > 0 else {
            return (texture, bitmap.generation, nil)
        }
        guard let copy = stage(bitmap, region: region, into: target) else { return nil }
        return (texture, bitmap.generation, copy)
    }

    /// Copies `region` of the CPU bitmap into a new shared staging buffer.
    /// A fresh buffer per upload means the CPU never writes memory a queued
    /// frame may still read.
    private func stage(_ bitmap: KoreAtlasBitmap, region: KoreAtlasBitmap.Region, into texture: MTLTexture) -> AtlasCopy? {
        let rowBytes = region.width * bitmap.bytesPerPixel
        guard let buffer = device.makeBuffer(length: rowBytes * region.height, options: .storageModeShared) else { return nil }
        buffer.label = "KoreAtlasStaging"
        bitmap.bytes.withUnsafeBytes { bytes in
            let target = buffer.contents()
            for row in 0..<region.height {
                let source = (region.y + row) * bitmap.bytesPerRow + region.x * bitmap.bytesPerPixel
                (target + row * rowBytes).copyMemory(from: bytes.baseAddress! + source, byteCount: rowBytes)
            }
        }
        return AtlasCopy(buffer: buffer, bytesPerRow: rowBytes, region: region, texture: texture)
    }

    private func encodeAtlasUpload(_ upload: AtlasUpload, into commandBuffer: MTLCommandBuffer) -> Bool {
        guard !upload.copies.isEmpty else { return true }
        guard let blit = commandBuffer.makeBlitCommandEncoder() else { return false }
        blit.label = "KoreAtlasUpload"
        for copy in upload.copies {
            blit.copy(from: copy.buffer, sourceOffset: 0, sourceBytesPerRow: copy.bytesPerRow,
                      sourceBytesPerImage: copy.bytesPerRow * copy.region.height,
                      sourceSize: MTLSize(width: copy.region.width, height: copy.region.height, depth: 1),
                      to: copy.texture, destinationSlice: 0, destinationLevel: 0,
                      destinationOrigin: MTLOrigin(x: copy.region.x, y: copy.region.y, z: 0))
        }
        blit.endEncoding()
        return true
    }

    private func commitAtlasUpload(_ upload: AtlasUpload) {
        coverageTexture = upload.coverage
        colorTexture = upload.color
        coverageGeneration = upload.coverageGeneration
        colorGeneration = upload.colorGeneration
        lastAtlasUploadBytes = upload.copies.reduce(0) { $0 + $1.buffer.length }
        atlas.markUploaded()
    }

    /// Atlas textures live in GPU memory and are only written by blits, so
    /// one storage mode works on unified and discrete GPUs alike.
    private func makeTexture(_ bitmap: KoreAtlasBitmap, format: MTLPixelFormat) -> MTLTexture? {
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: format, width: bitmap.width,
                                                                  height: bitmap.height, mipmapped: false)
        descriptor.usage = .shaderRead
        descriptor.storageMode = .private
        let texture = device.makeTexture(descriptor: descriptor)
        texture?.label = format == .r8Unorm ? "KoreCoverageAtlas" : "KoreColorAtlas"
        return texture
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
