#if os(macOS)
import AppKit
import MetalKit
import XCTest
@testable import KoreDesign

/// Records every window move, so a test can prove the view never left its window.
private final class RecordingMTKView: MTKView {
    var windowMoves: [Bool] = [] // true = moving into a window, false = leaving it
    override var acceptsFirstResponder: Bool { true }
    override func viewWillMove(toWindow newWindow: NSWindow?) {
        windowMoves.append(newWindow != nil)
        super.viewWillMove(toWindow: newWindow)
    }
}

@MainActor
final class KorePaneGlassHostViewTests: XCTestCase {
    private var window: NSWindow!
    private var host: KorePaneGlassHostView!
    private var terminal: RecordingMTKView!
    private var a11y = KoreAccessibilityDisplayOptions(reduceTransparency: false, increaseContrast: false)

    override func setUp() async throws {
        _ = NSApplication.shared
        window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 400, height: 300),
            styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        host = KorePaneGlassHostView(frame: window.contentView!.bounds, fillColor: .systemRed)
        host.autoresizingMask = [.width, .height]
        host.accessibilityOptionsProvider = { [unowned self] in self.a11y }
        window.contentView!.addSubview(host)
        terminal = RecordingMTKView(frame: .zero, device: MTLCreateSystemDefaultDevice())
        host.setHostedContent(terminal)
        window.contentView!.layoutSubtreeIfNeeded()
        XCTAssertTrue(window.makeFirstResponder(terminal))
        terminal.windowMoves.removeAll()
    }

    override func tearDown() async throws {
        window.close()
        window = nil
        host = nil
        terminal = nil
    }

    private func requireGlassOS() throws {
        guard #available(macOS 26.0, *) else { throw XCTSkip("NSGlassEffectView needs macOS 26") }
    }

    private func postAccessibilityChange() {
        NSWorkspace.shared.notificationCenter.post(
            name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
    }

    private func containsGlassView(_ view: NSView) -> Bool {
        if #available(macOS 26.0, *), view is NSGlassEffectView { return true }
        return view.subviews.contains(where: containsGlassView)
    }

    private func containsVisualEffectView(_ view: NSView) -> Bool {
        view is NSVisualEffectView || view.subviews.contains(where: containsVisualEffectView)
    }

    private func alpha(of color: CGColor?) -> CGFloat? {
        color.flatMap { NSColor(cgColor: $0)?.alphaComponent }
    }

    private func enterGlass() throws {
        try requireGlassOS()
        host.appearanceStyle = .glass
        host.wantsGlassBackdrop = true
        XCTAssertEqual(host.currentBackdrop, .glass)
        terminal.windowMoves.removeAll()
    }

    // MARK: Finding 1: first responder and window membership

    func testAccessibilityNotificationKeepsFirstResponderAndRebuildsNothing() throws {
        try enterGlass()
        let rebuilds = host.rebuildCount
        postAccessibilityChange()
        XCTAssertIdentical(window.firstResponder, terminal)
        XCTAssertEqual(host.rebuildCount, rebuilds)
        XCTAssertEqual(terminal.windowMoves, [])
    }

    func testSameValueAssignmentsRebuildNothing() throws {
        try enterGlass()
        let rebuilds = host.rebuildCount
        host.appearanceStyle = .glass
        host.wantsGlassBackdrop = true
        host.cornerRadius = 20
        host.glassTintColor = .systemBlue
        XCTAssertIdentical(window.firstResponder, terminal)
        XCTAssertEqual(host.rebuildCount, rebuilds)
        XCTAssertEqual(terminal.windowMoves, [])
    }

    func testFillModeIgnoresIrrelevantChanges() {
        host.appearanceStyle = .classic
        let rebuilds = host.rebuildCount
        postAccessibilityChange()
        host.appearanceStyle = .classic
        host.wantsGlassBackdrop = true // Classic never uses glass
        XCTAssertEqual(host.rebuildCount, rebuilds)
        XCTAssertEqual(terminal.windowMoves, [])
        XCTAssertIdentical(window.firstResponder, terminal)
    }

    func testRealStyleChangesNeverDetachContentOrDropFirstResponder() throws {
        try enterGlass()
        host.appearanceStyle = .classic
        XCTAssertEqual(host.currentBackdrop, .fill(opaque: false))
        XCTAssertIdentical(window.firstResponder, terminal)
        host.appearanceStyle = .glass
        XCTAssertEqual(host.currentBackdrop, .glass)
        XCTAssertIdentical(window.firstResponder, terminal)
        a11y.reduceTransparency = true
        postAccessibilityChange()
        XCTAssertEqual(host.currentBackdrop, .fill(opaque: true))
        XCTAssertIdentical(window.firstResponder, terminal)
        host.wantsGlassBackdrop = false
        a11y.reduceTransparency = false
        postAccessibilityChange()
        host.wantsGlassBackdrop = true
        XCTAssertEqual(host.currentBackdrop, .glass)

        XCTAssertIdentical(window.firstResponder, terminal)
        XCTAssertIdentical(terminal.window, window)
        XCTAssertFalse(terminal.windowMoves.contains(false), "terminal left the window: \(terminal.windowMoves)")
    }

    func testLeavingGlassRemovesTheGlassView() throws {
        try enterGlass()
        XCTAssertTrue(containsGlassView(host))
        host.appearanceStyle = .classic
        XCTAssertFalse(containsGlassView(host))
        XCTAssertIdentical(terminal.window, window)
    }

    // MARK: Finding 2: glass only when visible

    func testGlassStyleWithoutGlassBackdropKeepsAnOpaqueTerminal() {
        host.appearanceStyle = .glass
        host.wantsGlassBackdrop = false
        XCTAssertEqual(host.currentBackdrop, .fill(opaque: false))
        XCTAssertFalse(containsGlassView(host))
        XCTAssertTrue(host.hostedContentShouldBeOpaque)
        XCTAssertEqual(terminal.layer?.isOpaque, true)
    }

    func testGlassBackdropMakesTerminalTransparentAndRestoresIt() throws {
        var reported: [Bool] = []
        host.contentOpacityDidChange = { reported.append($0) }
        try enterGlass()
        XCTAssertTrue(containsGlassView(host))
        XCTAssertFalse(host.hostedContentShouldBeOpaque)
        XCTAssertEqual(terminal.layer?.isOpaque, false)
        XCTAssertEqual(alpha(of: terminal.layer?.backgroundColor), 0)

        host.wantsGlassBackdrop = false
        XCTAssertTrue(host.hostedContentShouldBeOpaque)
        XCTAssertEqual(terminal.layer?.isOpaque, true)
        XCTAssertEqual(reported, [false, true])
    }

    func testMacOS15FallsBackToFillEvenWhenGlassIsWanted() {
        host.glassAvailable = false
        host.appearanceStyle = .glass
        host.wantsGlassBackdrop = true
        XCTAssertEqual(host.currentBackdrop, .fill(opaque: false))
        XCTAssertFalse(containsGlassView(host))
        XCTAssertEqual(terminal.layer?.isOpaque, true)
    }

    func testContainerWrapsSplitTreeInGlassContainerWithZeroSpacing() throws {
        try requireGlassOS()
        let container = KorePaneGlassContainerView(frame: NSRect(x: 0, y: 0, width: 200, height: 100))
        guard #available(macOS 26.0, *) else { return }
        let glassContainer = try XCTUnwrap(container.glassContainer as? NSGlassEffectContainerView)
        XCTAssertEqual(glassContainer.spacing, 0)
        XCTAssertIdentical(glassContainer.contentView, container.contentView)
    }

    // MARK: Finding 3: Reduce Transparency is opaque

    func testReduceTransparencyFillIsOpaqueEvenWithTranslucentInputs() {
        host.fillColor = NSColor.systemRed.withAlphaComponent(0.2)
        host.fillOpacity = 0.3
        a11y.reduceTransparency = true
        postAccessibilityChange()
        XCTAssertEqual(host.currentBackdrop, .fill(opaque: true))
        XCTAssertEqual(alpha(of: host.layer?.backgroundColor), 1)
        XCTAssertFalse(containsGlassView(host))
        XCTAssertFalse(containsVisualEffectView(host))
    }

    func testDefaultFillColorIsOpaqueWindowBackground() {
        let plain = KorePaneGlassHostView(frame: NSRect(x: 0, y: 0, width: 10, height: 10))
        XCTAssertEqual(plain.fillColor, .windowBackgroundColor)
        plain.accessibilityOptionsProvider = { .init(reduceTransparency: true, increaseContrast: false) }
        XCTAssertEqual(alpha(of: plain.layer?.backgroundColor), 1)
    }

    // MARK: Finding 4: Classic pane is a themed fill with a hairline

    func testClassicUsesThemeFillAndHairlineWithoutVisualEffectView() {
        host.appearanceStyle = .classic
        host.fillOpacity = 0.6
        XCTAssertFalse(containsVisualEffectView(host))
        XCTAssertFalse(containsGlassView(host))
        let fill = try? XCTUnwrap(host.layer?.backgroundColor.flatMap { NSColor(cgColor: $0) })
        XCTAssertEqual(fill?.alphaComponent ?? 0, 0.6, accuracy: 0.001)
        XCTAssertEqual(host.layer?.borderWidth, 0.5)
        XCTAssertEqual(host.layer?.cornerRadius, 14)
        XCTAssertEqual(host.layer?.masksToBounds, true)
    }

    func testIncreaseContrastThickensBorderWithoutRebuild() {
        host.appearanceStyle = .classic
        let rebuilds = host.rebuildCount
        a11y.increaseContrast = true
        postAccessibilityChange()
        XCTAssertEqual(host.layer?.borderWidth, 1)
        XCTAssertEqual(host.rebuildCount, rebuilds)
        XCTAssertIdentical(window.firstResponder, terminal)
    }

    // MARK: Finding 7: layer state reset

    func testLayerStateIsResetWhenGlassReplacesFill() throws {
        try requireGlassOS()
        a11y.reduceTransparency = true
        postAccessibilityChange()
        host.wantsGlassBackdrop = true
        XCTAssertEqual(host.layer?.masksToBounds, true)
        XCTAssertEqual(host.layer?.cornerRadius, 14)

        a11y.reduceTransparency = false
        postAccessibilityChange()
        XCTAssertEqual(host.currentBackdrop, .glass)
        XCTAssertEqual(host.layer?.cornerRadius, 0)
        XCTAssertEqual(host.layer?.masksToBounds, false)
        XCTAssertNil(host.layer?.backgroundColor)
        XCTAssertEqual(host.layer?.borderWidth, 0)
    }
}
#endif
