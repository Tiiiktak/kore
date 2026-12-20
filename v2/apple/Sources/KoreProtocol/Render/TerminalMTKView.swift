#if canImport(MetalKit) && canImport(CoreText)
import MetalKit
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

/// Grid geometry reported to the owner whenever font, scale or view size changes.
public struct KoreTerminalLayout: Equatable, Sendable {
    public var metrics: KoreCellMetrics
    public var cols: Int
    public var rows: Int
}

/// An `MTKView` that draws a terminal grid on demand (no display link).
/// Redraws happen when the grid, selection, focus or size change, plus a
/// blink timer while the cursor blinks.
public final class KoreTerminalMTKView: MTKView {
    public let renderer: KoreMetalRenderer

    public var grid: KoreTerminalGrid? {
        didSet {
            guard let grid else {
                // Nothing to show: drop the old screen and stop blinking.
                renderer.clearGrid()
                updateBlinkTimer()
                requestDraw()
                return
            }
            renderer.update(grid: grid)
            // Like other terminals, show the cursor solid again whenever it
            // moves or the text on its row changes (typing, output).
            if oldValue?.cursor != grid.cursor || renderer.lastRebuiltRows.contains(grid.cursor.row) {
                restartBlink()
            } else {
                updateBlinkTimer()
            }
            requestDraw()
        }
    }

    public var selection: KoreGridSelection? {
        didSet { if selection != oldValue { renderer.selection = selection; requestDraw() } }
    }

    public var hoveredLink: KoreHoveredLink? {
        didSet { if hoveredLink != oldValue { renderer.hoveredLink = hoveredLink; requestDraw() } }
    }

    public var findHighlights: [KoreFindHighlight] = [] {
        didSet { if findHighlights != oldValue { renderer.findHighlights = findHighlights; requestDraw() } }
    }

    /// IME marked text drawn over the grid at the cursor; `nil` (or empty
    /// text, which is stored as `nil`) hides it. Never written to the grid.
    public var preedit: KorePreedit? {
        didSet {
            if let current = preedit, current.text.isEmpty { preedit = nil }
            guard preedit != oldValue else { return }
            if let preedit {
                renderer.setPreedit(text: preedit.text, cursorCol: preedit.cursorCol, cursorRow: preedit.cursorRow,
                                    caret: preedit.caret)
            } else {
                renderer.clearPreedit()
            }
            requestDraw()
        }
    }

    public var isTerminalFocused = true {
        didSet {
            guard isTerminalFocused != oldValue else { return }
            renderer.focused = isTerminalFocused
            updateBlinkTimer()
            requestDraw()
        }
    }

    public var theme: KoreRenderTheme {
        get { renderer.theme }
        set { renderer.theme = newValue; requestDraw() }
    }

    /// False lets content behind the view show through the default
    /// background (`KoreMetalRenderer.isOpaque`, `theme.backgroundOpacity`):
    /// the layer becomes non-opaque and frames clear with that alpha. True,
    /// the default, keeps an opaque layer and opaque frames.
    public var drawsOpaqueBackground = true {
        didSet {
            guard drawsOpaqueBackground != oldValue else { return }
            applyOpacity()
            requestDraw()
        }
    }

    private func applyOpacity() {
        renderer.isOpaque = drawsOpaqueBackground
        #if canImport(AppKit)
        layer?.isOpaque = drawsOpaqueBackground
        #else
        isOpaque = drawsOpaqueBackground
        layer.isOpaque = drawsOpaqueBackground
        backgroundColor = drawsOpaqueBackground ? nil : .clear
        #endif
    }

    public var fontName: String? {
        didSet { if fontName != oldValue, !settingFont { applyFont() } }
    }

    public var fontSize: CGFloat {
        didSet { if fontSize != oldValue, !settingFont { applyFont() } }
    }

    private var settingFont = false

    /// Changes font name and size together with one atlas rebuild.
    /// Setting `fontName` and `fontSize` one after the other rebuilds twice.
    public func setFont(name: String?, size: CGFloat) {
        guard name != fontName || size != fontSize else { return }
        settingFont = true
        fontName = name
        fontSize = size
        settingFont = false
        applyFont()
    }

    /// Padding around the grid, in points.
    public var contentInset: CGFloat = 4 {
        didSet { if contentInset != oldValue { reportLayout(); requestDraw() } }
    }

    /// Called with the new layout after font, scale, inset or size change.
    ///
    /// Delivery is deferred to the main queue, never made from inside a
    /// property setter or layout pass, so a SwiftUI host can update state
    /// from it without mutating state during a view update. Changes made in
    /// one run-loop turn coalesce into one call with the latest layout, and
    /// a layout equal to the last delivered one is not reported again.
    public var onLayoutChange: ((KoreTerminalLayout) -> Void)?
    /// The current layout, updated synchronously.
    public private(set) var layout: KoreTerminalLayout?
    private var deliveredLayout: KoreTerminalLayout?
    private var layoutDeliveryPending = false

    /// Internal so tests can observe the blink phase.
    private(set) var blinkTimer: Timer?

    public init?(fontName: String? = nil, fontSize: CGFloat = 13) {
        guard let renderer = try? KoreMetalRenderer(fontName: fontName, fontSize: fontSize, scale: 2) else { return nil }
        self.renderer = renderer
        self.fontName = fontName
        self.fontSize = fontSize
        super.init(frame: .zero, device: renderer.device)
        colorPixelFormat = KoreMetalRenderer.colorPixelFormat
        framebufferOnly = true
        isPaused = true
        enableSetNeedsDisplay = true
        autoResizeDrawable = true
        #if canImport(AppKit)
        layer?.isOpaque = true
        #else
        isOpaque = true
        // Moving between screens or a changed display zoom.
        registerForTraitChanges([UITraitDisplayScale.self]) { (view: KoreTerminalMTKView, _: UITraitCollection) in
            view.applyBackingScale()
        }
        #endif
    }

    @available(*, unavailable)
    required init(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    deinit { blinkTimer?.invalidate() }

    public var cellMetrics: KoreCellMetrics { renderer.metrics }

    /// The display scale, always at least 1. Off-window, UIKit reports a
    /// trait display scale of 0; keep the renderer's current scale then.
    var backingScale: CGFloat {
        #if canImport(AppKit)
        let scale = window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 0
        #else
        let scale = window?.screen.scale ?? traitCollection.displayScale
        #endif
        return scale >= 1 ? scale : max(1, renderer.font.scale)
    }

    private func applyFont() {
        renderer.setFont(name: fontName, size: fontSize, scale: backingScale)
        reportLayout()
        requestDraw()
    }

    private func reportLayout() {
        let metrics = renderer.metrics
        let size = metrics.gridSize(fitting: bounds.size, inset: contentInset)
        let next = KoreTerminalLayout(metrics: metrics, cols: size.cols, rows: size.rows)
        guard next != layout else { return }
        layout = next
        guard !layoutDeliveryPending else { return }
        layoutDeliveryPending = true
        DispatchQueue.main.async { [weak self] in self?.deliverLayout() }
    }

    private func deliverLayout() {
        layoutDeliveryPending = false
        guard let layout, layout != deliveredLayout else { return }
        deliveredLayout = layout
        onLayoutChange?(layout)
    }

    private func requestDraw() {
        #if canImport(AppKit)
        needsDisplay = true
        #else
        setNeedsDisplay()
        #endif
    }

    /// Starts a fresh blink cycle with the cursor visible.
    private func restartBlink() {
        blinkTimer?.invalidate()
        blinkTimer = nil
        renderer.blinkOn = true
        updateBlinkTimer()
    }

    private func updateBlinkTimer() {
        let shouldBlink = grid?.cursor.blinking == true && grid?.cursor.visible == true && isTerminalFocused
        if shouldBlink, blinkTimer == nil {
            let timer = Timer(timeInterval: 0.6, repeats: true) { [weak self] _ in
                guard let self else { return }
                self.renderer.blinkOn.toggle()
                self.requestDraw()
            }
            RunLoop.main.add(timer, forMode: .common)
            blinkTimer = timer
        } else if !shouldBlink, let timer = blinkTimer {
            timer.invalidate()
            blinkTimer = nil
            renderer.blinkOn = true
        }
    }

    #if canImport(AppKit)
    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        applyFont()
    }

    public override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        layer?.contentsScale = backingScale
        applyFont()
    }

    public override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        reportLayout()
    }
    #else
    public override func didMoveToWindow() {
        super.didMoveToWindow()
        // Removal from a window has no scale to adopt.
        guard window != nil else { return }
        applyBackingScale()
    }

    private func applyBackingScale() {
        let scale = backingScale
        if contentScaleFactor != scale { contentScaleFactor = scale }
        applyFont()
    }

    public override func layoutSubviews() {
        super.layoutSubviews()
        reportLayout()
    }
    #endif

    public override func draw(_ rect: CGRect) {
        // A collapsed view has no drawable worth asking for, and the
        // shaders divide by the viewport size.
        let size = drawableSize
        guard size.width >= 1, size.height >= 1 else { return }
        guard let pass = currentRenderPassDescriptor, let drawable = currentDrawable,
              let commandBuffer = renderer.commandQueue.makeCommandBuffer() else { return }
        let scale = Float(renderer.metrics.scale)
        renderer.gridOffset = SIMD2(repeating: (Float(contentInset) * scale).rounded())
        guard renderer.encode(into: commandBuffer, pass: pass, viewportSize: SIMD2(Float(size.width), Float(size.height))) else { return }
        commandBuffer.present(drawable)
        commandBuffer.commit()
    }
}
#endif
