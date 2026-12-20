import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

struct TerminalViewportView: View {
    let pane: KoreTerminalPaneState?
    let isActive: Bool
    let onInput: (Data) -> Void
    let onResize: (Int, Int) -> Void
    let onLoadScrollback: () -> Void

    var body: some View {
        ZStack {
            Color(red: 0.04, green: 0.045, blue: 0.055)
            if let pane, !pane.viewport.ansi.isEmpty || !pane.scrollback.isEmpty {
                let historyCount = pane.scrollback.orderedLines.count
                let text = Self.combinedText(pane: pane)
                TerminalANSIView(
                    text: text,
                    cursorX: pane.viewport.cursorX,
                    cursorY: pane.viewport.cursorY + historyCount,
                    cursorVisible: pane.viewport.cursorVisible,
                    cursorStyle: pane.viewport.cursorStyle,
                    historyLineCount: historyCount,
                    lineCount: TerminalGridLayout.rowCount(of: text),
                    hasMoreScrollback: pane.scrollback.hasMore,
                    isLoadingScrollback: pane.scrollback.isLoadingPage,
                    onLoadScrollback: onLoadScrollback
                )
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                    .padding(8)
            } else {
                VStack(spacing: 8) {
                    Image(systemName: "terminal")
                        .font(.title2)
                        .foregroundStyle(.secondary)
                    Text(pane?.started == true ? "Waiting for Output" : "Connecting…")
                        .font(.callout.weight(.medium))
                    if let error = pane?.lastError, !error.isEmpty {
                        Text(error)
                            .font(.caption)
                            .foregroundStyle(.red)
                            .multilineTextAlignment(.center)
                    }
                }
                .foregroundStyle(.secondary)
            }
        }
        .background(Color(red: 0.04, green: 0.045, blue: 0.055))
        .overlay(alignment: .topTrailing) { TerminalStatusBadge(pane: pane) }
        .overlay(alignment: .topLeading) {
            TerminalInputBridge(
                blockID: pane?.blockID ?? "",
                isActive: isActive,
                keyboard: .legacy(modeBits: pane?.viewport.modeBits ?? 0, onInput: onInput)
            )
                .frame(width: 1, height: 1)
                .opacity(0)
                .allowsHitTesting(false)
        }
        .background {
            GeometryReader { proxy in
                Color.clear
                    .onAppear { reportSize(proxy.size) }
                    .onChange(of: proxy.size) { _, newValue in reportSize(newValue) }
            }
        }
    }

    private func reportSize(_ size: CGSize) {
        let metrics = TerminalGridMetrics.standard
        let cols = max(20, min(500, Int((size.width - 16) / metrics.cellWidth)))
        let rows = max(5, min(200, Int((size.height - 16) / metrics.lineHeight)))
        onResize(cols, rows)
    }

    private static func combinedText(pane: KoreTerminalPaneState) -> String {
        let history = pane.scrollback.orderedLines.joined(separator: "\n")
        if history.isEmpty { return pane.viewport.ansi }
        if pane.viewport.ansi.isEmpty { return history }
        return history + "\n" + pane.viewport.ansi
    }
}

/// Connection dot and pending-input count shown in a pane's corner.
struct TerminalStatusBadge: View {
    let pane: KoreTerminalPaneState?

    var body: some View {
        // Rex shows a badge only while a pane is reconnecting
        // (`ReconnectingBadge`), never a steady status dot.
        if pane?.started != true || pane?.input.pending.isEmpty == false {
            badge
        }
    }

    private var badge: some View {
        HStack(spacing: 6) {
            if let pane, !pane.input.pending.isEmpty {
                Label("\(pane.input.pending.count)", systemImage: "arrow.triangle.2.circlepath")
                    .labelStyle(.iconOnly)
                    .help("Pending input acknowledgements: \(pane.input.pending.count)")
            }
            Circle()
                .fill(pane?.started == true ? .green : .orange)
                .frame(width: 7, height: 7)
        }
        .font(.caption)
        .padding(8)
        .koreGlassSurface(.interactive(), in: .capsule)
        .padding(8)
        .allowsHitTesting(false)
    }
}

/// Keyboard hooks of a terminal input view. Keys go to `onKey` to be
/// encoded with the pane's terminal modes; text an input method commits
/// goes to `onText` and is sent as typed; clipboard text goes to
/// `onPaste`. `onPreedit` receives the marked text to draw at the cursor
/// (empty when composition ends) with its caret in Characters.
struct TerminalKeyboardConfig {
    var optionAsAlt: () -> KoreOptionAsAlt
    var onKey: (KoreKeyEvent) -> Void
    var onText: (String) -> Void
    var onPaste: (String) -> Void
    /// The cursor cell, which input-method windows are placed next to.
    var cursorCell: () -> KoreGridPoint?
    /// Columns of the screen, to lay the preedit out as it is drawn.
    var gridColumns: () -> Int? = { nil }
    var onPreedit: (String, Int?) -> Void

    /// For panes without an engine: keys are encoded from the daemon's
    /// mode bits and the result handed to `onInput`.
    static func legacy(modeBits: UInt32, onInput: @escaping (Data) -> Void) -> TerminalKeyboardConfig {
        let bracketed = modeBits & KoreTerminalMode.bracketedPaste != 0
        return TerminalKeyboardConfig(
            optionAsAlt: { KoreOptionAsAlt.effective() },
            onKey: { event in
                let encoder = KoreKeyEncoder(options: KoreKeyEncoderOptions(modeBits: modeBits),
                                             optionAsAlt: KoreOptionAsAlt.effective())
                let bytes = encoder.encode(event)
                if !bytes.isEmpty { onInput(bytes) }
            },
            onText: { if !$0.isEmpty { onInput(Data($0.utf8)) } },
            onPaste: { if !$0.isEmpty { onInput(KoreTerminalPaste.encode($0, bracketed: bracketed)) } },
            cursorCell: { nil },
            onPreedit: { _, _ in }
        )
    }
}

/// Pointer handling for panes drawn by the Metal renderer: the input view
/// covers the pane and turns clicks, drags and scrolling into cell
/// coordinates. The ANSI fallback passes nil and keeps a hidden 1x1 input
/// view that only takes keyboard input.
struct TerminalPointerConfig {
    /// Cell size in points.
    var cellSize: CGSize
    /// Distance from the view's top-left corner to cell (0, 0), in points.
    var contentInset: CGFloat
    var onActivate: () -> Void
    /// Wheel or pan of this many lines (positive is toward older output) at
    /// a cell: the pane decides between scrolling its view, wheel reports
    /// and arrow keys.
    var onWheel: (Int, KoreGridPoint, KoreMouseModifiers) -> Void
    var onSelectionBegin: (KoreGridPoint, _ rectangular: Bool, KoreTerminalPaneRenderState.SelectionGranularity) -> Void
    var onSelectionExtend: (KoreGridPoint) -> Void
    var onSelectionClear: () -> Void
    var onSelectAll: () -> Void
    /// One autoscroll step for a selection drag at a point past the grid's
    /// edge; false when there is nothing (more) to scroll.
    var onAutoscroll: (KoreGridPoint) -> Bool
    var selectedText: () -> String?
    /// Whether clicks and motion go to the program right now.
    var reportsMouse: () -> Bool
    /// Sends one mouse event; `buttonsHeld` says whether any button is down.
    var onMouse: (KoreMouseAction, KoreMouseButton?, KoreGridPoint, KoreMouseModifiers, _ buttonsHeld: Bool) -> Void
    /// Whether a wheel or pan would do anything right now.
    var acceptsWheel: () -> Bool
    /// Resolves an OSC 8 or detected URL at a viewport cell.
    var hyperlinkAt: (KoreGridPoint) -> KoreHoveredLink? = { _ in nil }
    /// Notifies the view when the hovered link changes so Metal underlines it.
    var onHoveredLinkChange: (KoreHoveredLink?) -> Void = { _ in }
    /// Opens a clicked/tapped hyperlink URL.
    var onOpenURL: (URL) -> Void = { _ in }
    /// Emits DEC focus reporting (`\e[I` / `\e[O`) when mode 1004 is enabled.
    var onFocusChange: (Bool) -> Void = { _ in }
    /// Smooth pinch-to-zoom delta in font points.
    var onPinchZoom: (Double) -> Void = { _ in }

    /// The cell under `point`, a top-left-origin location in the view.
    /// Rows and columns may be negative or past the grid; callers clamp.
    func cell(at point: CGPoint) -> KoreGridPoint {
        guard cellSize.width > 0, cellSize.height > 0 else { return KoreGridPoint(row: 0, col: 0) }
        return KoreGridPoint(row: Int(((point.y - contentInset) / cellSize.height).rounded(.down)),
                             col: Int(((point.x - contentInset) / cellSize.width).rounded(.down)))
    }
}

private struct TerminalANSIView: View {
    let text: String
    let cursorX: Int
    let cursorY: Int
    let cursorVisible: Bool
    let cursorStyle: UInt8
    let historyLineCount: Int
    let lineCount: Int
    let hasMoreScrollback: Bool
    let isLoadingScrollback: Bool
    let onLoadScrollback: () -> Void

    @State private var didTriggerTopLoad = false

    var body: some View {
        ScrollView(.vertical) {
            ZStack(alignment: .topLeading) {
                LazyVStack(alignment: .leading, spacing: 0) {
                    if historyLineCount > 0 {
                        Color.clear
                            .frame(height: 1)
                            .onAppear { triggerLoadIfNeeded() }
                    }
                    TerminalGridView(
                        text: text,
                        cursorX: cursorX,
                        cursorY: cursorY,
                        cursorVisible: cursorVisible,
                        cursorStyle: cursorStyle
                    )
                    .frame(maxWidth: .infinity, alignment: .topLeading)
                    .onAppear {
                        if historyLineCount > 0 {
                            triggerLoadIfNeeded()
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .topLeading)
            }
            .frame(maxWidth: .infinity, alignment: .topLeading)
            .textSelection(.enabled)
        }
        .scrollIndicators(.visible)
        .onChange(of: isLoadingScrollback) { _, loading in
            if !loading { didTriggerTopLoad = false }
        }
    }

    private func triggerLoadIfNeeded() {
        guard hasMoreScrollback, !isLoadingScrollback, !didTriggerTopLoad else { return }
        didTriggerTopLoad = true
        onLoadScrollback()
    }
}

#if os(macOS)
import AppKit

struct TerminalInputBridge: NSViewRepresentable {
    /// The block the view types into. SwiftUI may reuse the view for
    /// another block; an unfinished composition is dropped then, so it is
    /// never committed into the wrong pane.
    let blockID: String
    let isActive: Bool
    let keyboard: TerminalKeyboardConfig
    var pointer: TerminalPointerConfig? = nil

    func makeNSView(context: Context) -> TerminalInputNSView {
        let view = TerminalInputNSView()
        view.blockID = blockID
        view.keyboard = keyboard
        view.pointer = pointer
        return view
    }

    func updateNSView(_ nsView: TerminalInputNSView, context: Context) {
        nsView.blockID = blockID
        nsView.keyboard = keyboard
        nsView.pointer = pointer
        let activated = isActive && !nsView.isActive
        nsView.isActive = isActive
        // Only when the pane becomes active: views update on every published
        // frame, and taking focus each time would steal it from sheets and
        // text fields. Clicks take focus themselves.
        guard activated else { return }
        DispatchQueue.main.async {
            guard nsView.isActive, let window = nsView.window, window.firstResponder !== nsView else { return }
            window.makeFirstResponder(nsView)
        }
    }
}

/// The pane's keyboard and pointer view. Keys go through AppKit's text
/// input system (`interpretKeyEvents`), so input methods, dead keys and
/// Option-composed characters work, and `KoreTextInputComposer` decides
/// what reaches the PTY, as in Ghostty's `SurfaceView`.
final class TerminalInputNSView: NSView, NSTextInputClient {
    /// Changing it drops an unfinished composition (pane reuse).
    var blockID = "" {
        didSet { if blockID != oldValue { endComposition() } }
    }
    var keyboard: TerminalKeyboardConfig?
    var pointer: TerminalPointerConfig?
    var isActive = false {
        didSet {
            guard isActive != oldValue else { return }
            updateTrackingAreas()
            if !isActive { endComposition() }
        }
    }
    private var trackingArea: NSTrackingArea?
    private var cursorArea: NSTrackingArea?
    /// Buttons whose press was reported to the program, so their release
    /// and drags are reported too.
    private var reportedButtons: Set<KoreMouseButton> = []
    /// Whether the current left-button drag selects text (rather than being
    /// reported to the program).
    private var isSelecting = false
    private var scrollRemainder: CGFloat = 0
    private var autoscrollTimer: Timer?
    private var lastDragPoint: CGPoint?
    private var hoveredLink: KoreHoveredLink?
    private var lastHoverCell: KoreGridPoint?
    private var lastHoverCommandHeld: Bool = false
    private var lastReportedFocus: Bool?
    private var windowObservers: [NSObjectProtocol] = []

    /// Internal so tests and the app's debug hooks can drive composition.
    private(set) lazy var composer = KoreTextInputComposer { [weak self] output in
        self?.deliver(output)
    }

    override var acceptsFirstResponder: Bool { true }
    override var mouseDownCanMoveWindow: Bool { false }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let cursorArea { removeTrackingArea(cursorArea) }
        // Every pane, focused or not, shows the I-beam (SwiftUI's hosting
        // view would otherwise reset it to the arrow).
        let cursor = NSTrackingArea(rect: bounds, options: [.cursorUpdate, .activeInKeyWindow, .inVisibleRect], owner: self)
        addTrackingArea(cursor)
        cursorArea = cursor
        if let trackingArea { removeTrackingArea(trackingArea) }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .mouseMoved, .activeInKeyWindow, .inVisibleRect],
            owner: self
        )
        addTrackingArea(area)
        trackingArea = area
    }

    private func reportFocus(_ focused: Bool) {
        guard lastReportedFocus != focused else { return }
        lastReportedFocus = focused
        pointer?.onFocusChange(focused)
    }

    private func updateHoverLink(at cell: KoreGridPoint?, commandHeld: Bool) {
        guard cell != lastHoverCell || commandHeld != lastHoverCommandHeld else { return }
        lastHoverCell = cell
        lastHoverCommandHeld = commandHeld
        let next: KoreHoveredLink? = cell.flatMap { pointer?.hyperlinkAt($0) }
        if next != hoveredLink {
            hoveredLink = next
            pointer?.onHoveredLinkChange(next)
        }
        if next != nil && commandHeld {
            NSCursor.pointingHand.set()
        } else if cell != nil {
            NSCursor.iBeam.set()
        }
    }

    override func mouseExited(with event: NSEvent) {
        updateHoverLink(at: nil, commandHeld: false)
        super.mouseExited(with: event)
    }

    override func magnify(with event: NSEvent) {
        guard let pointer else { super.magnify(with: event); return }
        let delta = Double(event.magnification) * 14.0
        if abs(delta) > 0.01 {
            pointer.onPinchZoom(delta)
        }
    }

    /// Shift bypasses mouse reporting so text can still be selected.
    private func reportsMouse(_ event: NSEvent) -> Bool {
        guard isActive, let pointer, !event.modifierFlags.contains(.shift) else { return false }
        return pointer.reportsMouse()
    }

    override func mouseDown(with event: NSEvent) {
        // A click may land while composing; let the input method see it
        // (it usually commits), as text views do.
        if composer.hasMarkedText, inputContext?.handleEvent(event) == true { return }
        if let pointer {
            pointer.onActivate()
            window?.makeFirstResponder(self)
        } else if isActive {
            window?.makeFirstResponder(self)
        }
        isSelecting = false
        if event.modifierFlags.contains(.command), let pointer,
           let link = pointer.hyperlinkAt(cell(event)) {
            pointer.onOpenURL(link.url)
            return
        }
        if reportsMouse(event) {
            press(.left, event)
        } else if let pointer {
            isSelecting = true
            let granularity: KoreTerminalPaneRenderState.SelectionGranularity =
                event.clickCount >= 3 ? .line : event.clickCount == 2 ? .word : .cell
            pointer.onSelectionBegin(cell(event), event.modifierFlags.contains(.option) && granularity == .cell, granularity)
        }
    }

    override func mouseUp(with event: NSEvent) {
        stopAutoscroll()
        if isSelecting {
            isSelecting = false
            if KoreSettingsWindowController.shared.store.bool(forKey: "terminal.selection.copy_on_select"),
               let text = pointer?.selectedText(), !text.isEmpty {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
            }
        } else {
            release(.left, event)
        }
    }

    override func rightMouseDown(with event: NSEvent) {
        if reportsMouse(event) { press(.right, event) } else { super.rightMouseDown(with: event) }
    }

    /// Rex's terminal menu (Copy, Paste, the splits, Float, Zoom, Close
    /// Pane, Reset Terminal). A program that reports the mouse gets the
    /// right button instead; Shift still opens the menu.
    override func menu(for event: NSEvent) -> NSMenu? {
        guard !reportsMouse(event) else { return nil }
        let hasSelection = pointer?.selectedText()?.isEmpty == false
        return PaneMenus.make(PaneCommand.terminalMenu, blockID: blockID, hasSelection: hasSelection)
    }

    /// Rex shows the I-beam over the terminal.
    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .iBeam)
    }

    override func cursorUpdate(with event: NSEvent) {
        if hoveredLink != nil && event.modifierFlags.contains(.command) {
            NSCursor.pointingHand.set()
        } else {
            NSCursor.iBeam.set()
        }
    }

    override func rightMouseUp(with event: NSEvent) {
        if reportedButtons.contains(.right) { release(.right, event) } else { super.rightMouseUp(with: event) }
    }

    override func otherMouseDown(with event: NSEvent) {
        if reportsMouse(event) { press(.middle, event) } else { super.otherMouseDown(with: event) }
    }

    override func otherMouseUp(with event: NSEvent) {
        if reportedButtons.contains(.middle) { release(.middle, event) } else { super.otherMouseUp(with: event) }
    }

    override func scrollWheel(with event: NSEvent) {
        guard let pointer else { super.scrollWheel(with: event); return }
        // Trackpads report points, wheels report lines.
        let lines = event.hasPreciseScrollingDeltas
            ? event.scrollingDeltaY / max(1, pointer.cellSize.height)
            : event.scrollingDeltaY * 3
        scrollRemainder += lines
        let whole = Int(scrollRemainder.rounded(.towardZero))
        guard whole != 0 else { return }
        scrollRemainder -= CGFloat(whole)
        pointer.onWheel(whole, cell(event), Self.modifiers(event.modifierFlags))
    }

    override func mouseMoved(with event: NSEvent) {
        let currentCell = cell(event)
        updateHoverLink(at: currentCell, commandHeld: event.modifierFlags.contains(.command))
        guard reportsMouse(event), let pointer else { super.mouseMoved(with: event); return }
        // Only modes 1003 and 1002 (with a button held) report motion; the
        // encoder decides and drops motion within one cell.
        pointer.onMouse(.motion, nil, currentCell, Self.modifiers(event.modifierFlags), false)
    }

    override func mouseDragged(with event: NSEvent) {
        if isSelecting, let pointer {
            let point = topLeftPoint(event)
            lastDragPoint = point
            pointer.onSelectionExtend(pointer.cell(at: point))
            if pointer.onAutoscroll(pointer.cell(at: point)) { startAutoscroll() } else { stopAutoscroll() }
            return
        }
        drag(.left, event)
    }

    override func rightMouseDragged(with event: NSEvent) { drag(.right, event) }
    override func otherMouseDragged(with event: NSEvent) { drag(.middle, event) }

    private func press(_ button: KoreMouseButton, _ event: NSEvent) {
        guard let pointer else { return }
        reportedButtons.insert(button)
        pointer.onMouse(.press, button, cell(event), Self.modifiers(event.modifierFlags), true)
    }

    private func release(_ button: KoreMouseButton, _ event: NSEvent) {
        guard reportedButtons.remove(button) != nil, let pointer else { return }
        pointer.onMouse(.release, button, cell(event), Self.modifiers(event.modifierFlags), !reportedButtons.isEmpty)
    }

    private func drag(_ button: KoreMouseButton, _ event: NSEvent) {
        guard reportedButtons.contains(button), let pointer else { return }
        pointer.onMouse(.motion, button, cell(event), Self.modifiers(event.modifierFlags), true)
    }

    /// Keeps scrolling while a selection drag rests past the top or bottom
    /// edge, as AppKit text views do.
    private func startAutoscroll() {
        guard autoscrollTimer == nil else { return }
        autoscrollTimer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] timer in
            MainActor.assumeIsolated {
                // A view released mid-drag must not leave the timer on the run loop.
                guard let self else { timer.invalidate(); return }
                guard self.isSelecting, self.window != nil, let pointer = self.pointer, let point = self.lastDragPoint,
                      pointer.onAutoscroll(pointer.cell(at: point)) else { self.stopAutoscroll(); return }
            }
        }
    }

    private func stopAutoscroll() {
        autoscrollTimer?.invalidate()
        autoscrollTimer = nil
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        for token in windowObservers { NotificationCenter.default.removeObserver(token) }
        windowObservers.removeAll()
        if let window {
            let center = NotificationCenter.default
            windowObservers.append(center.addObserver(forName: NSWindow.didBecomeKeyNotification, object: window, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    if self.window?.firstResponder === self { self.reportFocus(true) }
                }
            })
            windowObservers.append(center.addObserver(forName: NSWindow.didResignKeyNotification, object: window, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    self?.reportFocus(false)
                }
            })
        } else {
            stopAutoscroll()
            isSelecting = false
            updateHoverLink(at: nil, commandHeld: false)
            reportFocus(false)
            endComposition()
        }
    }

    isolated deinit {
        autoscrollTimer?.invalidate()
        for token in windowObservers { NotificationCenter.default.removeObserver(token) }
    }

    private func topLeftPoint(_ event: NSEvent) -> CGPoint {
        let location = convert(event.locationInWindow, from: nil)
        return CGPoint(x: location.x, y: isFlipped ? location.y : bounds.height - location.y)
    }

    /// The cell under the event; may lie outside the grid (callers clamp).
    private func cell(_ event: NSEvent) -> KoreGridPoint {
        pointer?.cell(at: topLeftPoint(event)) ?? KoreGridPoint(row: 0, col: 0)
    }

    private static func modifiers(_ flags: NSEvent.ModifierFlags) -> KoreMouseModifiers {
        var value: KoreMouseModifiers = []
        if flags.contains(.shift) { value.insert(.shift) }
        if flags.contains(.option) { value.insert(.option) }
        if flags.contains(.control) { value.insert(.control) }
        if flags.contains(.command) { value.insert(.command) }
        return value
    }

    // MARK: - Keyboard

    override func keyDown(with event: NSEvent) {
        guard isActive, let keyboard else { super.keyDown(with: event); return }
        // Command shortcuts the menus did not take go up the chain (beep),
        // as in a text view; Command is never sent to the program.
        if event.modifierFlags.contains(.command), !composer.hasMarkedText { super.keyDown(with: event); return }
        let translation = KoreMacKeyInput.translationEvent(event, optionAsAlt: keyboard.optionAsAlt())
        let composingBefore = composer.hasMarkedText
        let sourceBefore = composingBefore ? nil : KoreMacKeyInput.currentInputSourceID()
        composer.beginKey()
        // Input methods and dead keys run here and call back into
        // setMarkedText / insertText / doCommand.
        interpretKeyEvents([translation])
        // A key that switched the input source (Ctrl+Space, Caps Lock for
        // an input method) belongs to the system, as in Ghostty.
        if !composingBefore, sourceBefore != KoreMacKeyInput.currentInputSourceID() {
            composer.abandonKey()
            return
        }
        composer.endKey(KoreMacKeyInput.keyEvent(event, translation: translation))
    }

    override func keyUp(with event: NSEvent) {
        // Releases only produce bytes in kitty report-events mode.
        guard isActive, let keyboard, !composer.hasMarkedText, !event.modifierFlags.contains(.command) else {
            super.keyUp(with: event)
            return
        }
        let translation = KoreMacKeyInput.translationEvent(event, optionAsAlt: keyboard.optionAsAlt())
        keyboard.onKey(KoreMacKeyInput.keyEvent(event, translation: translation))
    }

    override func flagsChanged(with event: NSEvent) {
        updateHoverLink(at: lastHoverCell, commandHeld: event.modifierFlags.contains(.command))
        // Modifier presses only produce bytes in kitty report-all mode.
        if isActive, let keyboard, !composer.hasMarkedText, let key = KoreMacKeyInput.modifierKeyEvent(event) {
            keyboard.onKey(key)
        }
        super.flagsChanged(with: event)
    }

    /// Commands AppKit maps keys to (moveUp:, insertNewline:, ...). The
    /// key itself is encoded when `keyDown` ends, so nothing to do here;
    /// without this override NSResponder would beep.
    override func doCommand(by selector: Selector) {}

    /// Ghostty's special cases: AppKit offers Ctrl+Return and Ctrl+/ as key
    /// equivalents (a context-menu shortcut, and a beep), so they never
    /// reach `keyDown`. Everything else, Command shortcuts included even
    /// while composing, is left to the menus.
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard event.type == .keyDown, isActive, window?.firstResponder === self else { return false }
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        let equivalent: String
        switch event.charactersIgnoringModifiers {
        case "\r" where flags.contains(.control):
            equivalent = "\r"
        case "/" where flags.contains(.control) && flags.isDisjoint(with: [.shift, .command, .option]):
            // Ctrl+/ is Ctrl+_ (0x1F), as in Ghostty.
            equivalent = "_"
        default:
            return false
        }
        guard let rewritten = NSEvent.keyEvent(
            with: .keyDown, location: event.locationInWindow, modifierFlags: event.modifierFlags,
            timestamp: event.timestamp, windowNumber: event.windowNumber, context: nil,
            characters: equivalent, charactersIgnoringModifiers: equivalent,
            isARepeat: event.isARepeat, keyCode: event.keyCode
        ) else { return false }
        keyDown(with: rewritten)
        return true
    }

    override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted, window?.isKeyWindow != false {
            reportFocus(true)
        }
        return accepted
    }

    override func resignFirstResponder() -> Bool {
        reportFocus(false)
        endComposition()
        return super.resignFirstResponder()
    }

    /// Drops an unfinished composition without sending it.
    func endComposition() {
        guard composer.hasMarkedText else { return }
        inputContext?.discardMarkedText()
        composer.discardMarkedText()
    }

    private func deliver(_ output: KoreTextInputComposer.Output) {
        guard let keyboard else { return }
        switch output {
        case .key(let key): keyboard.onKey(key)
        case .text(let text): keyboard.onText(text)
        case .preedit(let text, let caret): keyboard.onPreedit(text, caret)
        }
    }

    // MARK: NSTextInputClient

    func insertText(_ string: Any, replacementRange: NSRange) {
        guard isActive, let text = Self.plainString(string) else { return }
        composer.insertText(text)
    }

    func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        guard isActive, let text = Self.plainString(string) else { return }
        composer.setMarkedText(text, selectedRange: selectedRange)
    }

    /// AppKit input methods commit through `insertText` before unmarking,
    /// so the marked text is dropped here (Ghostty does the same).
    func unmarkText() {
        composer.unmarkText(commit: false)
    }

    func hasMarkedText() -> Bool { composer.hasMarkedText }

    func markedRange() -> NSRange { composer.markedRange }

    /// The insertion point inside the marked text, or an empty range at
    /// the start of the (empty) document.
    func selectedRange() -> NSRange {
        composer.hasMarkedText ? composer.markedSelection : NSRange(location: 0, length: 0)
    }

    func validAttributesForMarkedText() -> [NSAttributedString.Key] {
        [.underlineStyle, .underlineColor, .markedClauseSegment]
    }

    /// The document is only the marked text; nothing of the terminal's
    /// screen is offered to the input method.
    func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? {
        let marked = composer.markedText as NSString
        guard range.location != NSNotFound, range.location <= marked.length else { return nil }
        let clipped = NSRange(location: range.location, length: min(range.length, marked.length - range.location))
        actualRange?.pointee = clipped
        return NSAttributedString(string: marked.substring(with: clipped))
    }

    func characterIndex(for point: NSPoint) -> Int {
        composer.hasMarkedText ? 0 : NSNotFound
    }

    /// Where the input method puts its candidate window: the cursor cell
    /// (plus the caret's offset inside the marked text), in screen
    /// coordinates.
    func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        actualRange?.pointee = range
        let local = caretRect(atUTF16Offset: range.location == NSNotFound ? 0 : range.location)
        guard let window else { return local }
        return window.convertToScreen(convert(local, to: nil))
    }

    /// The cell of the caret `offset` units into the marked text, in this
    /// view's coordinates, laid out as the preedit is drawn.
    func caretRect(atUTF16Offset offset: Int) -> NSRect {
        guard let pointer, let cursor = keyboard?.cursorCell() else {
            return NSRect(x: 0, y: 0, width: 1, height: max(bounds.height, 1))
        }
        // Where the renderer draws it: shifted left at the right edge.
        let cell = KoreTextInputComposer.caretCell(markedText: composer.markedText, utf16Offset: offset, cursor: cursor,
                                                   cols: keyboard?.gridColumns() ?? Int.max / 4)
        let x = pointer.contentInset + CGFloat(cell.col) * pointer.cellSize.width
        let top = pointer.contentInset + CGFloat(cell.row) * pointer.cellSize.height
        let y = isFlipped ? top : bounds.height - top - pointer.cellSize.height
        return NSRect(x: x, y: y, width: pointer.cellSize.width, height: pointer.cellSize.height)
    }

    private static func plainString(_ string: Any) -> String? {
        if let attributed = string as? NSAttributedString { return attributed.string }
        return string as? String
    }

    // MARK: - Clipboard

    @objc func paste(_ sender: Any?) {
        guard isActive, let text = NSPasteboard.general.string(forType: .string), !text.isEmpty else { return }
        keyboard?.onPaste(text)
    }

    @objc func copy(_ sender: Any?) {
        guard let text = pointer?.selectedText(), !text.isEmpty else { NSSound.beep(); return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    func cut(_ sender: Any?) {}

    override func selectAll(_ sender: Any?) {
        guard let pointer else { super.selectAll(sender); return }
        pointer.onSelectAll()
    }
}
#else
import UIKit

struct TerminalInputBridge: UIViewRepresentable {
    /// The block the view types into. SwiftUI may reuse the view for
    /// another block; an unfinished composition is dropped then, so it is
    /// never committed into the wrong pane.
    let blockID: String
    let isActive: Bool
    let keyboard: TerminalKeyboardConfig
    var pointer: TerminalPointerConfig? = nil
    var stickyModifiers: IOSStickyModifierState? = nil

    @Environment(\.koreIOSStickyModifiers) private var envStickyModifiers

    func makeUIView(context: Context) -> TerminalInputUIView {
        let view = TerminalInputUIView()
        view.stickyModifiers = stickyModifiers ?? envStickyModifiers
        view.blockID = blockID
        view.keyboard = keyboard
        view.pointer = pointer
        view.backgroundColor = .clear
        return view
    }

    func updateUIView(_ uiView: TerminalInputUIView, context: Context) {
        uiView.stickyModifiers = stickyModifiers ?? envStickyModifiers
        uiView.blockID = blockID
        uiView.keyboard = keyboard
        uiView.pointer = pointer
        let wasActive = uiView.isActive
        uiView.isActive = isActive
        // Hand off first responder cleanly to the newly active pane whenever the
        // outgoing pane held focus or a hardware keyboard is attached; otherwise
        // keep the tap-to-raise software keyboard behavior.
        if wasActive && !isActive, uiView.isFirstResponder {
            IOSTerminalFocusCoordinator.shared.noteDeactivatedFirstResponder(uiView)
        } else if !wasActive && isActive {
            IOSTerminalFocusCoordinator.shared.noteActivated(uiView)
        }
    }
}

/// A position in the input view's document, which is only the marked text
/// (UTF-16 offsets).
final class TerminalTextPosition: UITextPosition {
    let offset: Int
    init(_ offset: Int) { self.offset = offset }
}

final class TerminalTextRange: UITextRange {
    let range: NSRange
    init(_ range: NSRange) { self.range = range }
    override var start: UITextPosition { TerminalTextPosition(range.location) }
    override var end: UITextPosition { TerminalTextPosition(range.location + range.length) }
    override var isEmpty: Bool { range.length == 0 }
}

/// The pane's keyboard and touch view. It adopts `UITextInput` so
/// input methods can show marked text and the candidate bar; typed and
/// committed text is sent as is (never as a paste), and hardware keys go
/// through `pressesBegan`/`pressesEnded` and the key encoder.
final class TerminalInputUIView: UIView, UITextInput {
    private let fallbackStickyModifiers = IOSStickyModifierState()
    var stickyModifiers: IOSStickyModifierState? {
        didSet {
            guard stickyModifiers !== oldValue else { return }
            if let accessory = loadedAccessoryView {
                accessory.stickyModifiers = activeStickyModifiers
            }
        }
    }
    private var activeStickyModifiers: IOSStickyModifierState {
        stickyModifiers ?? fallbackStickyModifiers
    }

    /// Changing it drops an unfinished composition (pane reuse). Only clears sticky Ctrl
    /// when this view actually owned focus (never on initial mount or inactive pane updates).
    var blockID = "" {
        didSet {
            if blockID != oldValue {
                endComposition()
                stopKeyRepeat()
                if !oldValue.isEmpty, isFirstResponder {
                    activeStickyModifiers.clear()
                }
            }
        }
    }
    var keyboard: TerminalKeyboardConfig?
    var isActive = false {
        didSet {
            if !isActive, oldValue {
                endComposition()
                stopKeyRepeat()
                if isFirstResponder {
                    activeStickyModifiers.clear()
                }
            }
        }
    }
    /// Setting a config installs the touch gestures (tap to focus, pan to
    /// scroll, long-press drag to select, edit menu to copy).
    var pointer: TerminalPointerConfig? {
        didSet { if pointer != nil, editMenu == nil { installGestures() } }
    }
    private var editMenu: UIEditMenuInteraction?
    private var scrollPan: UIPanGestureRecognizer?
    private lazy var scrollPanDelegate = ScrollPanDelegate(view: self)
    private var scrollRemainder: CGFloat = 0
    private var lastPanY: CGFloat = 0
    private var lastReportedFocus: Bool?
    private var lastPinchScale: CGFloat = 1.0
    private var pendingLongPressURL: URL?
    /// Presses the encoder handled, so their releases go to it too.
    private var encodedPresses: [ObjectIdentifier: KoreKeyEvent] = [:]
    /// Presses consumed by `KoreKeyRouter`, so repeats route and releases don't leak to `super`.
    private var routedPresses: [ObjectIdentifier: UIKey] = [:]
    /// Presses whose action already ran via `UIKeyCommand`, kept only so changes/releases don't leak to `super`.
    private var suppressedCommandPresses: Set<ObjectIdentifier> = []
    private enum RepeatTarget {
        case encoded(KoreKeyEvent)
        case routed(UIKey)

        var modifiers: KoreKeyModifiers {
            switch self {
            case .encoded(let event): return event.modifiers
            case .routed(let key): return TerminalInputUIView.modifiers(key.modifierFlags)
            }
        }
    }
    private var repeatingPressID: ObjectIdentifier?
    private var repeatingTarget: RepeatTarget?
    private var repeatDelayTimer: Timer?
    private var repeatIntervalTimer: Timer?
    private var autoscrollTimer: Timer?
    private var isDraggingSelection = false
    private var lastSelectionPoint: CGPoint?
    private var loadedAccessoryView: IOSTerminalInputAccessoryView?
    private lazy var glassAccessoryView: IOSTerminalInputAccessoryView = {
        let bar = IOSTerminalInputAccessoryView(pasteTarget: self, stickyModifiers: activeStickyModifiers)
        bar.onKey = { [weak self] event in
            guard let self, self.isActive else { return }
            self.keyboard?.onKey(event)
        }
        bar.onText = { [weak self] text in
            guard let self, self.isActive else { return }
            self.keyboard?.onText(text)
        }
        bar.onPaste = { [weak self] in
            self?.paste(nil)
        }
        bar.onDismissKeyboard = { [weak self] in
            _ = self?.resignFirstResponder()
        }
        bar.onSwipeUpComposer = { [weak self] in
            NotificationCenter.default.post(name: .koreIOSOpenComposer, object: self?.window?.windowScene)
        }
        loadedAccessoryView = bar
        return bar
    }()
    override var inputAccessoryView: UIView? { glassAccessoryView }
    override var canBecomeFirstResponder: Bool { true }

    /// Exposes Rex's keymap shortcuts to the iPadOS Cmd-hold discoverability HUD with
    /// `wantsPriorityOverSystemBehavior` and labels taken from the keymap.
    override var keyCommands: [UIKeyCommand]? {
        IOSWorkspaceActions.shared.discoverableKeyCommands(
            action: #selector(handleDiscoverableKeyCommand(_:)),
            in: window?.windowScene
        )
    }

    @objc private func handleDiscoverableKeyCommand(_ command: UIKeyCommand) {
        if let input = command.input, hasHeldRoutedPress(input: input, modifiers: command.modifierFlags) {
            return
        }
        IOSWorkspaceActions.shared.performKeyCommand(command, in: window?.windowScene)
    }

    private func hasHeldRoutedPress(input: String, modifiers: UIKeyModifierFlags) -> Bool {
        let relevantMask: UIKeyModifierFlags = [.command, .control, .alternate, .shift]
        let targetMods = modifiers.intersection(relevantMask)
        for key in routedPresses.values {
            guard let press = KoreIOSKeyChord.press(for: key),
                  let mapped = KoreIOSKeyChord.uiKeyCommandInput(press.chord) else { continue }
            if mapped.input == input && mapped.modifiers.intersection(relevantMask) == targetMods {
                return true
            }
        }
        return false
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        pasteConfiguration = UIPasteConfiguration(forAccepting: String.self)
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(handleAppResignActive(_:)), name: UIApplication.willResignActiveNotification, object: nil)
        center.addObserver(self, selector: #selector(handleAppResignActive(_:)), name: UIApplication.didEnterBackgroundNotification, object: nil)
        center.addObserver(self, selector: #selector(handleSceneWillDeactivate(_:)), name: UIScene.willDeactivateNotification, object: nil)
        center.addObserver(self, selector: #selector(handleWindowDidResignKey(_:)), name: UIWindow.didResignKeyNotification, object: nil)
        center.addObserver(self, selector: #selector(handleWindowDidBecomeKey(_:)), name: UIWindow.didBecomeKeyNotification, object: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
        repeatDelayTimer?.invalidate()
        repeatIntervalTimer?.invalidate()
        autoscrollTimer?.invalidate()
    }

    private func reportFocus(_ focused: Bool) {
        guard lastReportedFocus != focused else { return }
        lastReportedFocus = focused
        pointer?.onFocusChange(focused)
    }

    @objc private func handleAppResignActive(_ note: Notification) {
        stopKeyRepeat()
        reportFocus(false)
    }

    @objc private func handleSceneWillDeactivate(_ note: Notification) {
        if let scene = note.object as? UIScene, let myScene = window?.windowScene, scene !== myScene {
            return
        }
        stopKeyRepeat()
        reportFocus(false)
    }

    @objc private func handleWindowDidResignKey(_ note: Notification) {
        if let resigned = note.object as? UIWindow, let myWindow = window, resigned !== myWindow {
            return
        }
        stopKeyRepeat()
        reportFocus(false)
    }

    @objc private func handleWindowDidBecomeKey(_ note: Notification) {
        if let became = note.object as? UIWindow, let myWindow = window, became !== myWindow {
            return
        }
        if isFirstResponder { reportFocus(true) }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            IOSTerminalFocusCoordinator.shared.register(self)
            if isActive {
                IOSTerminalFocusCoordinator.shared.noteActivated(self)
            }
        } else {
            stopKeyRepeat()
            stopSelectionAutoscroll()
            isDraggingSelection = false
            IOSTerminalFocusCoordinator.shared.unregister(self)
        }
    }

    private(set) lazy var composer = KoreTextInputComposer { [weak self] output in
        self?.deliver(output)
    }

    // MARK: UITextInputTraits

    var autocorrectionType: UITextAutocorrectionType = .no
    var autocapitalizationType: UITextAutocapitalizationType = .none
    var spellCheckingType: UITextSpellCheckingType = .no
    var smartQuotesType: UITextSmartQuotesType = .no
    var smartDashesType: UITextSmartDashesType = .no
    var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
    var inlinePredictionType: UITextInlinePredictionType = .no
    /// `.default`: `.asciiCapable` limits the keyboard
    /// switcher to ASCII-capable keyboards (no emoji keyboard).
    var keyboardType: UIKeyboardType = .default
    var keyboardAppearance: UIKeyboardAppearance = .dark
    var returnKeyType: UIReturnKeyType = .default

    private func installGestures() {
        let menu = UIEditMenuInteraction(delegate: nil)
        addInteraction(menu)
        editMenu = menu

        let singleTap = UITapGestureRecognizer(target: self, action: #selector(handleTap(_:)))
        singleTap.numberOfTapsRequired = 1

        let doubleTap = UITapGestureRecognizer(target: self, action: #selector(handleDoubleTap(_:)))
        doubleTap.numberOfTapsRequired = 2

        let tripleTap = UITapGestureRecognizer(target: self, action: #selector(handleTripleTap(_:)))
        tripleTap.numberOfTapsRequired = 3

        doubleTap.require(toFail: tripleTap)
        singleTap.require(toFail: doubleTap)

        addGestureRecognizer(singleTap)
        addGestureRecognizer(doubleTap)
        addGestureRecognizer(tripleTap)

        let pan = UIPanGestureRecognizer(target: self, action: #selector(handlePan(_:)))
        pan.maximumNumberOfTouches = 1
        pan.delegate = scrollPanDelegate
        scrollPan = pan
        addGestureRecognizer(pan)
        let press = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress(_:)))
        press.minimumPressDuration = 0.35
        addGestureRecognizer(press)
        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
        addGestureRecognizer(pinch)
    }

    @objc private func handleTap(_ gesture: UITapGestureRecognizer) {
        pointer?.onActivate()
        if let pointer {
            let cell = pointer.cell(at: gesture.location(in: self))
            if !pointer.reportsMouse(), let link = pointer.hyperlinkAt(cell) {
                pointer.onHoveredLinkChange(link)
                pointer.onOpenURL(link.url)
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { [weak self] in
                    self?.pointer?.onHoveredLinkChange(nil)
                }
                return
            }
        }
        pointer?.onSelectionClear()
        becomeFirstResponder()
    }

    @objc private func handleDoubleTap(_ gesture: UITapGestureRecognizer) {
        guard let pointer else { return }
        pointer.onActivate()
        let location = gesture.location(in: self)
        let cell = pointer.cell(at: location)
        pointer.onSelectionBegin(cell, false, .word)
        editMenu?.presentEditMenu(with: UIEditMenuConfiguration(identifier: nil, sourcePoint: location))
    }

    @objc private func handleTripleTap(_ gesture: UITapGestureRecognizer) {
        guard let pointer else { return }
        pointer.onActivate()
        let location = gesture.location(in: self)
        let cell = pointer.cell(at: location)
        pointer.onSelectionBegin(cell, false, .line)
        editMenu?.presentEditMenu(with: UIEditMenuConfiguration(identifier: nil, sourcePoint: location))
    }

    @objc private func handlePinch(_ gesture: UIPinchGestureRecognizer) {
        guard let pointer else { return }
        switch gesture.state {
        case .began:
            lastPinchScale = gesture.scale
        case .changed:
            let ratio = gesture.scale / max(0.01, lastPinchScale)
            let delta = Double((ratio - 1.0) * 14.0)
            if abs(delta) >= 0.2 {
                pointer.onPinchZoom(delta)
                lastPinchScale = gesture.scale
            }
        default:
            lastPinchScale = 1.0
        }
    }

    @objc private func handlePan(_ gesture: UIPanGestureRecognizer) {
        guard let pointer else { return }
        let y = gesture.translation(in: self).y
        switch gesture.state {
        case .began:
            lastPanY = y
            scrollRemainder = 0
        case .changed:
            // Dragging down reveals older output; on the alternate screen
            // the pane turns it into arrow keys or wheel reports.
            scrollRemainder += (y - lastPanY) / max(1, pointer.cellSize.height)
            lastPanY = y
            let whole = Int(scrollRemainder.rounded(.towardZero))
            if whole != 0 {
                scrollRemainder -= CGFloat(whole)
                pointer.onWheel(whole, pointer.cell(at: gesture.location(in: self)), [])
            }
        default:
            break
        }
    }

    @objc private func handleLongPress(_ gesture: UILongPressGestureRecognizer) {
        guard let pointer else { return }
        let location = gesture.location(in: self)
        let cell = pointer.cell(at: location)
        switch gesture.state {
        case .began:
            // Selecting does not raise the keyboard; only a tap does.
            pointer.onActivate()
            isDraggingSelection = true
            lastSelectionPoint = location
            let link = pointer.hyperlinkAt(cell)
            pendingLongPressURL = link?.url
            pointer.onHoveredLinkChange(link)
            pointer.onSelectionBegin(cell, false, .word)
        case .changed:
            lastSelectionPoint = location
            pointer.onSelectionExtend(cell)
            if shouldAutoscroll(at: location, cell: cell, pointer: pointer) {
                startSelectionAutoscroll()
            } else {
                stopSelectionAutoscroll()
            }
        case .ended:
            isDraggingSelection = false
            stopSelectionAutoscroll()
            pointer.onSelectionExtend(cell)
            editMenu?.presentEditMenu(with: UIEditMenuConfiguration(identifier: nil, sourcePoint: location))
        default:
            isDraggingSelection = false
            stopSelectionAutoscroll()
            break
        }
    }

    private func shouldAutoscroll(at location: CGPoint, cell: KoreGridPoint, pointer: TerminalPointerConfig) -> Bool {
        let edgeBand: CGFloat = max(28, pointer.cellSize.height * 1.5)
        if location.y < edgeBand {
            let aboveCell = KoreGridPoint(row: -1, col: cell.col)
            return pointer.onAutoscroll(aboveCell)
        }
        if location.y > bounds.height - edgeBand {
            let belowRow = Int(ceil(bounds.height / max(1, pointer.cellSize.height))) + 1
            let belowCell = KoreGridPoint(row: belowRow, col: cell.col)
            return pointer.onAutoscroll(belowCell)
        }
        return pointer.onAutoscroll(cell)
    }

    private func startSelectionAutoscroll() {
        guard autoscrollTimer == nil else { return }
        autoscrollTimer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] timer in
            MainActor.assumeIsolated {
                guard let self else { timer.invalidate(); return }
                guard self.isDraggingSelection, self.window != nil,
                      let pointer = self.pointer, let point = self.lastSelectionPoint else {
                    self.stopSelectionAutoscroll()
                    return
                }
                let cell = pointer.cell(at: point)
                if !self.shouldAutoscroll(at: point, cell: cell, pointer: pointer) {
                    self.stopSelectionAutoscroll()
                }
            }
        }
    }

    private func stopSelectionAutoscroll() {
        autoscrollTimer?.invalidate()
        autoscrollTimer = nil
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if action == #selector(copy(_:)) { return pointer?.selectedText()?.isEmpty == false }
        if action == #selector(paste(_:)) { return isActive && UIPasteboard.general.hasStrings }
        if action == #selector(openDetectedLink(_:)) { return pendingLongPressURL != nil }
        return super.canPerformAction(action, withSender: sender)
    }

    @objc private func openDetectedLink(_ sender: Any?) {
        guard let url = pendingLongPressURL else { return }
        pendingLongPressURL = nil
        pointer?.onHoveredLinkChange(nil)
        pointer?.onOpenURL(url)
    }

    override func copy(_ sender: Any?) {
        guard let text = pointer?.selectedText(), !text.isEmpty else { return }
        UIPasteboard.general.string = text
    }

    override func paste(_ sender: Any?) {
        guard isActive, let text = UIPasteboard.general.string, !text.isEmpty else { return }
        keyboard?.onPaste(text)
    }

    override func paste(itemProviders: [NSItemProvider]) {
        guard isActive else { return }
        for provider in itemProviders where provider.canLoadObject(ofClass: String.self) {
            _ = provider.loadObject(ofClass: String.self) { [weak self] object, _ in
                guard let text = object, !text.isEmpty else { return }
                DispatchQueue.main.async {
                    guard let self, self.isActive else { return }
                    self.keyboard?.onPaste(text)
                }
            }
            return
        }
    }

    /// Limits the horizontal-pan / no-scrollback veto strictly to this view's own `scrollPan`
    /// recognizer so enclosing paging scroll views (`TabView(.page)`) are never blocked.
    private final class ScrollPanDelegate: NSObject, UIGestureRecognizerDelegate {
        weak var view: TerminalInputUIView?
        init(view: TerminalInputUIView) { self.view = view }

        func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
            guard let view, gestureRecognizer === view.scrollPan,
                  let pan = gestureRecognizer as? UIPanGestureRecognizer else {
                return true
            }
            let velocity = pan.velocity(in: view)
            if abs(velocity.x) > abs(velocity.y) { return false }
            if view.pointer?.acceptsWheel() == false { return false }
            return true
        }
    }

    @discardableResult
    override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted { reportFocus(true) }
        return accepted
    }

    override func resignFirstResponder() -> Bool {
        reportFocus(false)
        endComposition()
        stopKeyRepeat()
        activeStickyModifiers.clear()
        return super.resignFirstResponder()
    }

    func endComposition() {
        guard composer.hasMarkedText else { return }
        inputDelegate?.textWillChange(self)
        composer.discardMarkedText()
        inputDelegate?.textDidChange(self)
    }

    private func deliver(_ output: KoreTextInputComposer.Output) {
        guard let keyboard else { return }
        switch output {
        case .key(let key): keyboard.onKey(key)
        case .text(let text): keyboard.onText(text)
        case .preedit(let text, let caret): keyboard.onPreedit(text, caret)
        }
    }

    // MARK: Hardware keyboard

    private var optionAsAlt: KoreOptionAsAlt { keyboard?.optionAsAlt() ?? .none }

    private func route(_ key: UIKey, action: KoreKeyAction, charactersOverride: String? = nil) -> KoreHardwareKeyRouting.Route {
        guard let physical = KorePhysicalKey(hidUsage: key.keyCode.rawValue) else { return .textSystem }
        return KoreHardwareKeyRouting.route(
            action: action, key: physical, modifiers: Self.modifiers(key.modifierFlags),
            characters: charactersOverride ?? key.characters,
            charactersIgnoringModifiers: key.charactersIgnoringModifiers,
            composing: composer.hasMarkedText, inputLanguage: textInputMode?.primaryLanguage, optionAsAlt: optionAsAlt
        )
    }

    private static let keyRepeatInitialDelay: TimeInterval = 0.40
    private static let keyRepeatInterval: TimeInterval = 0.033

    private func startKeyRepeat(for pressID: ObjectIdentifier, target: RepeatTarget) {
        stopKeyRepeat()
        repeatingPressID = pressID
        repeatingTarget = target
        repeatDelayTimer = Timer.scheduledTimer(withTimeInterval: Self.keyRepeatInitialDelay, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.repeatingPressID == pressID else { return }
                self.fireKeyRepeat()
                self.repeatIntervalTimer = Timer.scheduledTimer(withTimeInterval: Self.keyRepeatInterval, repeats: true) { [weak self] _ in
                    MainActor.assumeIsolated {
                        guard let self, self.repeatingPressID == pressID else { return }
                        self.fireKeyRepeat()
                    }
                }
            }
        }
    }

    private func fireKeyRepeat() {
        guard isActive,
              isFirstResponder,
              !composer.hasMarkedText,
              let window,
              window.isKeyWindow,
              UIApplication.shared.applicationState == .active,
              window.windowScene == nil || window.windowScene?.activationState == .foregroundActive,
              let target = repeatingTarget else {
            stopKeyRepeat()
            return
        }
        switch target {
        case .encoded(var event):
            event.action = .repeat
            keyboard?.onKey(event)
        case .routed(let key):
            guard case .consumed(shouldRepeat: true) = IOSWorkspaceActions.shared.handleHardwareKey(key, in: window.windowScene, isRepeat: true) else {
                stopKeyRepeat()
                return
            }
        }
    }

    private func stopKeyRepeat() {
        repeatDelayTimer?.invalidate()
        repeatDelayTimer = nil
        repeatIntervalTimer?.invalidate()
        repeatIntervalTimer = nil
        repeatingPressID = nil
        repeatingTarget = nil
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        guard isActive, let keyboard else { super.pressesBegan(presses, with: event); return }
        var passOn = Set<UIPress>()
        for press in presses {
            let pressID = ObjectIdentifier(press)
            if !composer.hasMarkedText, let key = press.key {
                switch IOSWorkspaceActions.shared.handleHardwareKey(key, in: window?.windowScene, isRepeat: false) {
                case .forwarded:
                    break
                case .suppressedByCommand:
                    activeStickyModifiers.clear()
                    suppressedCommandPresses.insert(pressID)
                    continue
                case .consumed(let shouldRepeat):
                    activeStickyModifiers.clear()
                    routedPresses[pressID] = key
                    let isModifier = KorePhysicalKey(hidUsage: key.keyCode.rawValue)?.isModifier ?? false
                    if shouldRepeat && !isModifier {
                        startKeyRepeat(for: pressID, target: .routed(key))
                    }
                    continue
                }
            }
            guard let key = press.key, case let .encode(keyEvent) = route(key, action: .press) else {
                passOn.insert(press)
                continue
            }
            activeStickyModifiers.clear()
            encodedPresses[pressID] = keyEvent
            keyboard.onKey(keyEvent)
            if !keyEvent.key.isModifier {
                startKeyRepeat(for: pressID, target: .encoded(keyEvent))
            }
        }
        if !passOn.isEmpty { super.pressesBegan(passOn, with: event) }
    }

    override func pressesChanged(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        updateKeyRepeatForChangedPresses(presses)
        let passOn = presses.filter {
            let id = ObjectIdentifier($0)
            return encodedPresses[id] == nil && routedPresses[id] == nil && !suppressedCommandPresses.contains(id)
        }
        if !passOn.isEmpty { super.pressesChanged(passOn, with: event) }
    }

    /// Keeps repeat in sync when a modifier (e.g. Shift or Cmd) changes while a key is held:
    /// an encoded repeat switches to the unmodified key when all modifiers are released, and
    /// stops on any other modifier change so a modified key is never repeated after release.
    private func updateKeyRepeatForChangedPresses(_ presses: Set<UIPress>) {
        guard let activePressID = repeatingPressID else { return }
        for press in presses {
            guard let target = repeatingTarget else { return }
            let pressID = ObjectIdentifier(press)
            if pressID == activePressID {
                guard let key = press.key else {
                    stopKeyRepeat()
                    return
                }
                let newMods = Self.modifiers(key.modifierFlags)
                switch target {
                case .encoded(let oldEvent):
                    guard newMods != oldEvent.modifiers else { continue }
                    if newMods.isEmpty,
                       case let .encode(updatedEvent) = route(
                           key,
                           action: .press,
                           charactersOverride: key.charactersIgnoringModifiers
                       ),
                       !updatedEvent.key.isModifier {
                        encodedPresses[pressID] = updatedEvent
                        repeatingTarget = .encoded(updatedEvent)
                    } else {
                        stopKeyRepeat()
                        return
                    }
                case .routed(let oldKey):
                    if newMods != Self.modifiers(oldKey.modifierFlags) {
                        stopKeyRepeat()
                        return
                    }
                }
            } else if let key = press.key,
                      let physical = KorePhysicalKey(hidUsage: key.keyCode.rawValue),
                      physical.isModifier {
                let flag = Self.modifierFlag(for: physical)
                if !flag.isEmpty,
                   target.modifiers.contains(flag),
                   !Self.modifiers(key.modifierFlags).contains(flag) {
                    stopKeyRepeat()
                    return
                }
            }
        }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        endPresses(presses) { super.pressesEnded($0, with: event) }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        endPresses(presses) { super.pressesCancelled($0, with: event) }
    }

    /// Releases of encoded presses go to the encoder (bytes only in kitty
    /// report-events mode); routed presses stop repeating; releasing a modifier
    /// carried by the active repeat target stops repeating so a modified key
    /// never keeps firing after Shift/Cmd/Ctrl/Option is lifted; the rest are passed on.
    private func endPresses(_ presses: Set<UIPress>, passOn: (Set<UIPress>) -> Void) {
        var rest = Set<UIPress>()
        for press in presses {
            let pressID = ObjectIdentifier(press)
            if repeatingPressID == pressID {
                stopKeyRepeat()
            } else if let target = repeatingTarget {
                let physicalKey = encodedPresses[pressID]?.key
                    ?? press.key.flatMap { KorePhysicalKey(hidUsage: $0.keyCode.rawValue) }
                if let physicalKey, physicalKey.isModifier {
                    let releasedMod = Self.modifierFlag(for: physicalKey)
                    if !releasedMod.isEmpty, target.modifiers.contains(releasedMod) {
                        stopKeyRepeat()
                    }
                }
            }
            if var keyEvent = encodedPresses.removeValue(forKey: pressID) {
                keyEvent.action = .release
                keyboard?.onKey(keyEvent)
            } else if routedPresses.removeValue(forKey: pressID) != nil {
                continue
            } else if suppressedCommandPresses.remove(pressID) != nil {
                continue
            } else {
                rest.insert(press)
            }
        }
        if !rest.isEmpty { passOn(rest) }
    }

    private static func modifierFlag(for physicalKey: KorePhysicalKey) -> KoreKeyModifiers {
        switch physicalKey {
        case .shiftLeft, .shiftRight: return .shift
        case .controlLeft, .controlRight: return .control
        case .altLeft, .altRight: return .option
        case .metaLeft, .metaRight: return .command
        case .capsLock: return .capsLock
        default: return []
        }
    }

    private static func modifiers(_ flags: UIKeyModifierFlags) -> KoreKeyModifiers {
        var mods: KoreKeyModifiers = []
        if flags.contains(.shift) { mods.insert(.shift) }
        if flags.contains(.control) { mods.insert(.control) }
        if flags.contains(.alternate) { mods.insert(.option) }
        if flags.contains(.command) { mods.insert(.command) }
        if flags.contains(.alphaShift) { mods.insert(.capsLock) }
        return mods
    }

    // MARK: UIKeyInput

    var hasText: Bool { true }

    /// The software keyboard and UIKit's text system (hardware typing
    /// with an input method or dead key) end up here.
    func insertText(_ text: String) {
        guard isActive else { return }
        let wasMarked = composer.hasMarkedText
        // UIKit started this edit, so no textWillChange/textDidChange here
        // (those are for changes the view makes itself). Committing empties
        // the document and moves the selection to 0; say so afterwards.
        defer {
            if wasMarked {
                DispatchQueue.main.async { [weak self] in
                    guard let self else { return }
                    self.inputDelegate?.selectionDidChange(self)
                }
            }
        }
        // Consume sticky Ctrl unconditionally on any non-composing insert so it
        // never leaks onto a subsequent keystroke.
        let hadStickyCtrl = !wasMarked ? activeStickyModifiers.consumeCtrl() : false
        let stickyMods: KoreKeyModifiers = hadStickyCtrl ? .control : []

        // Return and Tab from the software keyboard are keys, so kitty
        // modes and the encoder see them (with sticky Ctrl applied if latched).
        if !wasMarked, text == "\n" || text == "\r" {
            keyboard?.onKey(KoreKeyEvent(key: .enter, modifiers: stickyMods))
            return
        }
        if !wasMarked, text == "\t" {
            keyboard?.onKey(KoreKeyEvent(key: .tab, modifiers: stickyMods))
            return
        }
        // Sticky Ctrl from the software keyboard accessory row turns the next
        // single ASCII character into a Ctrl-modified KoreKeyEvent.
        if hadStickyCtrl, text.count == 1, let ch = text.lowercased().first,
           let physical = Self.physicalKey(forASCIICharacter: ch) {
            keyboard?.onKey(KoreKeyEvent(key: physical, modifiers: .control, text: String(ch)))
            return
        }
        composer.insertText(text)
    }

    private static func physicalKey(forASCIICharacter ch: Character) -> KorePhysicalKey? {
        for key in KorePhysicalKey.allCases {
            if let scalar = key.usCharacter, Character(scalar) == ch {
                return key
            }
        }
        return nil
    }

    func deleteBackward() {
        guard isActive else { return }
        // An input method edits its own marked text through setMarkedText.
        if composer.hasMarkedText { return }
        let mods: KoreKeyModifiers = activeStickyModifiers.consumeCtrl() ? .control : []
        keyboard?.onKey(KoreKeyEvent(key: .backspace, modifiers: mods))
    }

    // MARK: UITextInput

    weak var inputDelegate: UITextInputDelegate?
    var markedTextStyle: [NSAttributedString.Key: Any]?
    lazy var tokenizer: UITextInputTokenizer = UITextInputStringTokenizer(textInput: self)

    private var documentLength: Int { (composer.markedText as NSString).length }

    private func offset(_ position: UITextPosition) -> Int {
        min(max(0, (position as? TerminalTextPosition)?.offset ?? 0), documentLength)
    }

    private func nsRange(_ range: UITextRange) -> NSRange {
        if let range = range as? TerminalTextRange { return range.range }
        let start = offset(range.start)
        return NSRange(location: start, length: max(0, offset(range.end) - start))
    }

    func text(in range: UITextRange) -> String? {
        let marked = composer.markedText as NSString
        let range = nsRange(range)
        guard range.location + range.length <= marked.length else { return nil }
        return marked.substring(with: range)
    }

    /// Autocorrection and similar replacements: commit the text.
    func replace(_ range: UITextRange, withText text: String) {
        insertText(text)
    }

    var selectedTextRange: UITextRange? {
        get { TerminalTextRange(composer.hasMarkedText ? composer.markedSelection : NSRange(location: 0, length: 0)) }
        set {}
    }

    var markedTextRange: UITextRange? {
        composer.hasMarkedText ? TerminalTextRange(composer.markedRange) : nil
    }

    func setMarkedText(_ markedText: String?, selectedRange: NSRange) {
        guard isActive else { return }
        composer.setMarkedText(markedText ?? "", selectedRange: selectedRange)
    }

    func setAttributedMarkedText(_ markedText: NSAttributedString?, selectedRange: NSRange) {
        setMarkedText(markedText?.string, selectedRange: selectedRange)
    }

    /// UIKit commits marked text by unmarking it.
    func unmarkText() {
        composer.unmarkText(commit: true)
    }

    var beginningOfDocument: UITextPosition { TerminalTextPosition(0) }
    var endOfDocument: UITextPosition { TerminalTextPosition(documentLength) }

    func textRange(from fromPosition: UITextPosition, to toPosition: UITextPosition) -> UITextRange? {
        let a = offset(fromPosition), b = offset(toPosition)
        return TerminalTextRange(NSRange(location: min(a, b), length: abs(b - a)))
    }

    func position(from position: UITextPosition, offset delta: Int) -> UITextPosition? {
        let target = offset(position) + delta
        guard target >= 0, target <= documentLength else { return nil }
        return TerminalTextPosition(target)
    }

    func position(from position: UITextPosition, in direction: UITextLayoutDirection, offset delta: Int) -> UITextPosition? {
        switch direction {
        case .left, .up: return self.position(from: position, offset: -delta)
        default: return self.position(from: position, offset: delta)
        }
    }

    func compare(_ position: UITextPosition, to other: UITextPosition) -> ComparisonResult {
        let a = offset(position), b = offset(other)
        return a < b ? .orderedAscending : a > b ? .orderedDescending : .orderedSame
    }

    func offset(from: UITextPosition, to toPosition: UITextPosition) -> Int {
        offset(toPosition) - offset(from)
    }

    func position(within range: UITextRange, farthestIn direction: UITextLayoutDirection) -> UITextPosition? {
        switch direction {
        case .left, .up: return range.start
        default: return range.end
        }
    }

    func characterRange(byExtending position: UITextPosition, in direction: UITextLayoutDirection) -> UITextRange? {
        switch direction {
        case .left, .up: return textRange(from: beginningOfDocument, to: position)
        default: return textRange(from: position, to: endOfDocument)
        }
    }

    func baseWritingDirection(for position: UITextPosition, in direction: UITextStorageDirection) -> NSWritingDirection {
        .leftToRight
    }

    func setBaseWritingDirection(_ writingDirection: NSWritingDirection, for range: UITextRange) {}

    /// The candidate bar and system loupe anchor to the cursor cell.
    func firstRect(for range: UITextRange) -> CGRect {
        let range = nsRange(range)
        let start = caretRect(atUTF16Offset: range.location)
        let end = caretRect(atUTF16Offset: range.location + range.length)
        return CGRect(x: start.minX, y: start.minY, width: max(end.minX - start.minX, start.width), height: start.height)
    }

    func caretRect(for position: UITextPosition) -> CGRect {
        let rect = caretRect(atUTF16Offset: offset(position))
        return CGRect(x: rect.minX, y: rect.minY, width: 2, height: rect.height)
    }

    /// The cell of the caret `offset` units into the marked text, in this
    /// view's coordinates, laid out as the preedit is drawn.
    func caretRect(atUTF16Offset offset: Int) -> CGRect {
        guard let pointer, let cursor = keyboard?.cursorCell() else {
            return CGRect(x: 0, y: 0, width: 1, height: max(bounds.height, 1))
        }
        let cell = KoreTextInputComposer.caretCell(markedText: composer.markedText, utf16Offset: offset, cursor: cursor,
                                                   cols: keyboard?.gridColumns() ?? Int.max / 4)
        return CGRect(x: pointer.contentInset + CGFloat(cell.col) * pointer.cellSize.width,
                      y: pointer.contentInset + CGFloat(cell.row) * pointer.cellSize.height,
                      width: pointer.cellSize.width, height: pointer.cellSize.height)
    }

    func selectionRects(for range: UITextRange) -> [UITextSelectionRect] { [] }

    func closestPosition(to point: CGPoint) -> UITextPosition? { endOfDocument }

    func closestPosition(to point: CGPoint, within range: UITextRange) -> UITextPosition? { range.end }

    func characterRange(at point: CGPoint) -> UITextRange? { nil }
}
#endif
