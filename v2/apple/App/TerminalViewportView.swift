import SwiftUI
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
                    Text(pane?.started == true ? "正在等待终端输出" : "正在连接终端")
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
                isActive: isActive,
                modeBits: pane?.viewport.modeBits ?? 0,
                onInput: onInput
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
        HStack(spacing: 6) {
            if let pane, !pane.input.pending.isEmpty {
                Label("\(pane.input.pending.count)", systemImage: "arrow.triangle.2.circlepath")
                    .labelStyle(.iconOnly)
                    .help("有 \(pane.input.pending.count) 个输入等待确认")
            }
            Circle()
                .fill(pane?.started == true ? .green : .orange)
                .frame(width: 7, height: 7)
        }
        .font(.caption)
        .padding(8)
        .background(.regularMaterial, in: Capsule())
        .padding(8)
        .allowsHitTesting(false)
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
    /// Positive values scroll toward older output.
    var onScroll: (Int) -> Void
    var onSelectionBegin: (KoreGridPoint, _ rectangular: Bool) -> Void
    var onSelectionExtend: (KoreGridPoint) -> Void
    var onSelectionClear: () -> Void
    var selectedText: () -> String?
    /// Whether the pane has history to scroll into right now.
    var canScroll: () -> Bool = { true }

    /// Metrics of the ANSI fallback renderer (`TerminalGridMetrics`), with
    /// no pointer actions.
    static let legacy = TerminalPointerConfig(
        cellSize: CGSize(width: TerminalGridMetrics.standard.cellWidth, height: TerminalGridMetrics.standard.lineHeight),
        contentInset: 0, onActivate: {}, onScroll: { _ in }, onSelectionBegin: { _, _ in },
        onSelectionExtend: { _ in }, onSelectionClear: {}, selectedText: { nil }, canScroll: { false }
    )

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
    let isActive: Bool
    let modeBits: UInt32
    let onInput: (Data) -> Void
    var pointer: TerminalPointerConfig? = nil

    func makeNSView(context: Context) -> TerminalInputNSView {
        let view = TerminalInputNSView()
        view.onInput = onInput
        view.pointer = pointer
        return view
    }

    func updateNSView(_ nsView: TerminalInputNSView, context: Context) {
        nsView.onInput = onInput
        nsView.pointer = pointer
        let activated = isActive && !nsView.isActive
        nsView.isActive = isActive
        nsView.modeBits = modeBits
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

final class TerminalInputNSView: NSView {
    var onInput: ((Data) -> Void)?
    var pointer: TerminalPointerConfig?
    var isActive = false { didSet { if isActive != oldValue { updateTrackingAreas() } } }
    var modeBits: UInt32 = 0
    private var trackingArea: NSTrackingArea?
    private var mouseDownButton: Int?
    /// Whether the current left-button drag selects text (rather than being
    /// reported to the program).
    private var isSelecting = false
    private var scrollRemainder: CGFloat = 0

    private var applicationCursorKeys: Bool {
        (modeBits & KoreTerminalMode.appCursorKeys) != 0
    }

    private var mouseReporting: Bool {
        (modeBits & KoreTerminalMode.mouseAny) != 0
    }

    private var sgrMouse: Bool {
        (modeBits & KoreTerminalMode.mouseSGR) != 0
    }

    private var bracketedPaste: Bool {
        (modeBits & KoreTerminalMode.bracketedPaste) != 0
    }

    override var acceptsFirstResponder: Bool { true }
    override var mouseDownCanMoveWindow: Bool { false }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let trackingArea { removeTrackingArea(trackingArea) }
        guard isActive else { return }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .mouseMoved, .activeInKeyWindow, .inVisibleRect],
            owner: self
        )
        addTrackingArea(area)
        trackingArea = area
    }

    /// Shift bypasses mouse reporting so text can still be selected.
    private func reportsMouse(_ event: NSEvent) -> Bool {
        isActive && mouseReporting && !event.modifierFlags.contains(.shift)
    }

    override func mouseDown(with event: NSEvent) {
        if let pointer {
            pointer.onActivate()
            window?.makeFirstResponder(self)
        } else if isActive {
            window?.makeFirstResponder(self)
        }
        isSelecting = false
        if reportsMouse(event) {
            sendMouse(event, button: 0, pressed: true)
        } else if let pointer {
            isSelecting = true
            pointer.onSelectionBegin(pointer.cell(at: topLeftPoint(event)), event.modifierFlags.contains(.option))
        }
    }

    override func mouseUp(with event: NSEvent) {
        if isSelecting {
            isSelecting = false
        } else {
            sendMouse(event, button: mouseDownButton ?? 0, pressed: false)
        }
        mouseDownButton = nil
    }

    override func rightMouseDown(with event: NSEvent) {
        sendMouse(event, button: 2, pressed: true)
    }

    override func rightMouseUp(with event: NSEvent) {
        sendMouse(event, button: 2, pressed: false)
    }

    override func otherMouseDown(with event: NSEvent) {
        sendMouse(event, button: 1, pressed: true)
    }

    override func otherMouseUp(with event: NSEvent) {
        sendMouse(event, button: 1, pressed: false)
    }

    override func scrollWheel(with event: NSEvent) {
        guard isActive, mouseReporting else {
            guard let pointer else { super.scrollWheel(with: event); return }
            // Trackpads report points, wheels report lines.
            let lines = event.hasPreciseScrollingDeltas
                ? event.scrollingDeltaY / max(1, pointer.cellSize.height)
                : event.scrollingDeltaY * 3
            scrollRemainder += lines
            let whole = Int(scrollRemainder.rounded(.towardZero))
            if whole != 0 {
                scrollRemainder -= CGFloat(whole)
                pointer.onScroll(whole)
            }
            return
        }
        guard event.scrollingDeltaY != 0 else { return }
        let point = cellPoint(for: event)
        let button = event.scrollingDeltaY > 0 ? 64 : 65
        sendMouse(button: button, point: point, pressed: true, flags: event.modifierFlags)
    }

    override func mouseMoved(with event: NSEvent) {
        guard isActive, mouseReporting else { super.mouseMoved(with: event); return }
        sendMouse(button: 35, point: cellPoint(for: event), pressed: true, flags: event.modifierFlags)
    }

    override func mouseDragged(with event: NSEvent) {
        if isSelecting, let pointer {
            pointer.onSelectionExtend(pointer.cell(at: topLeftPoint(event)))
            return
        }
        guard isActive, mouseReporting else { super.mouseDragged(with: event); return }
        sendMouse(button: (mouseDownButton ?? 0) + 32, point: cellPoint(for: event), pressed: true, flags: event.modifierFlags)
    }

    private func sendMouse(_ event: NSEvent, button: Int, pressed: Bool) {
        guard isActive, mouseReporting else { return }
        if pressed { mouseDownButton = button }
        sendMouse(button: button, point: cellPoint(for: event), pressed: pressed, flags: event.modifierFlags)
    }

    private func sendMouse(button: Int, point: (x: Int, y: Int), pressed: Bool, flags: NSEvent.ModifierFlags) {
        let modifiers = Self.mouseModifiers(for: flags)
        onInput?(KoreTerminalInput.mouse(
            button: button,
            x: point.x,
            y: point.y,
            pressed: pressed,
            modifiers: modifiers,
            sgr: sgrMouse
        ))
    }

    private func topLeftPoint(_ event: NSEvent) -> CGPoint {
        let location = convert(event.locationInWindow, from: nil)
        return CGPoint(x: location.x, y: isFlipped ? location.y : bounds.height - location.y)
    }

    /// 1-based cell for mouse reports.
    private func cellPoint(for event: NSEvent) -> (x: Int, y: Int) {
        let config = pointer ?? TerminalPointerConfig.legacy
        let cell = config.cell(at: topLeftPoint(event))
        return (max(1, cell.col + 1), max(1, cell.row + 1))
    }

    private static func mouseModifiers(for flags: NSEvent.ModifierFlags) -> Int {
        var value = 0
        if flags.contains(.shift) { value |= 4 }
        if flags.contains(.option) { value |= 8 }
        if flags.contains(.control) { value |= 16 }
        return value
    }

    override func keyDown(with event: NSEvent) {
        guard isActive else { super.keyDown(with: event); return }
        // Command shortcuts belong to the menus (copy, paste, ...), not the PTY.
        if event.modifierFlags.contains(.command) { super.keyDown(with: event); return }
        if let key = Self.specialKey(for: event.keyCode) {
            onInput?(KoreTerminalInput.key(
                key,
                control: event.modifierFlags.contains(.control),
                option: event.modifierFlags.contains(.option),
                applicationCursorKeys: applicationCursorKeys
            ))
            return
        }
        if event.keyCode == 36 || event.keyCode == 76 {
            onInput?(KoreTerminalInput.key(.enter)); return
        }
        if event.keyCode == 48 {
            onInput?(KoreTerminalInput.key(.tab, control: event.modifierFlags.contains(.control))); return
        }
        if event.keyCode == 53 {
            onInput?(KoreTerminalInput.key(.escape)); return
        }
        if event.modifierFlags.contains(.control), let characters = event.characters, !characters.isEmpty {
            onInput?(KoreTerminalInput.key(.character(characters), control: true)); return
        }
        if event.modifierFlags.contains(.option), let characters = event.characters, !characters.isEmpty {
            onInput?(KoreTerminalInput.key(.character(characters), option: true)); return
        }
        if let characters = event.characters, !characters.isEmpty {
            onInput?(Data(characters.utf8)); return
        }
        super.keyDown(with: event)
    }

    override func insertText(_ string: Any) {
        guard isActive else { return }
        let text: String
        if let attributed = string as? NSAttributedString { text = attributed.string }
        else if let plain = string as? String { text = plain }
        else { return }
        if !text.isEmpty { onInput?(Data(text.utf8)) }
    }

    override func doCommand(by selector: Selector) {}
    override func performKeyEquivalent(with event: NSEvent) -> Bool { false }

    @objc func paste(_ sender: Any?) {
        guard isActive, let text = NSPasteboard.general.string(forType: .string), !text.isEmpty else { return }
        onInput?(KoreTerminalInput.paste(text, bracketed: bracketedPaste))
    }

    @objc func copy(_ sender: Any?) {
        guard let text = pointer?.selectedText(), !text.isEmpty else { NSSound.beep(); return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    func cut(_ sender: Any?) {}
    override func selectAll(_ sender: Any?) {}

    private static func specialKey(for keyCode: UInt16) -> KoreTerminalKey? {
        switch keyCode {
        case 123: return .arrowLeft
        case 124: return .arrowRight
        case 125: return .arrowDown
        case 126: return .arrowUp
        case 115: return .home
        case 119: return .end
        case 116: return .pageUp
        case 121: return .pageDown
        case 117: return .deleteForward
        case 114: return .insert
        case 51: return .backspace
        case 122: return .f1
        case 120: return .f2
        case 99: return .f3
        case 118: return .f4
        case 96: return .f5
        case 97: return .f6
        case 98: return .f7
        case 100: return .f8
        case 101: return .f9
        case 103: return .f10
        case 105: return .f11
        case 106: return .f12
        default: return nil
        }
    }
}
#else
import UIKit

struct TerminalInputBridge: UIViewRepresentable {
    let isActive: Bool
    let modeBits: UInt32
    let onInput: (Data) -> Void
    var pointer: TerminalPointerConfig? = nil

    func makeUIView(context: Context) -> TerminalInputUIView {
        let view = TerminalInputUIView()
        view.onInput = onInput
        view.pointer = pointer
        view.backgroundColor = .clear
        return view
    }

    func updateUIView(_ uiView: TerminalInputUIView, context: Context) {
        uiView.onInput = onInput
        uiView.pointer = pointer
        let deactivated = !isActive && uiView.isActive
        uiView.isActive = isActive
        uiView.modeBits = modeBits
        // The keyboard comes up on an explicit tap on the terminal only;
        // selecting a pane some other way does not raise it, and later view
        // updates never bring back a keyboard the user dismissed.
        if deactivated, uiView.isFirstResponder {
            DispatchQueue.main.async { uiView.resignFirstResponder() }
        }
    }
}

final class TerminalInputUIView: UIView, UIKeyInput {
    var onInput: ((Data) -> Void)?
    var isActive = false
    var modeBits: UInt32 = 0
    /// Setting a config installs the touch gestures (tap to focus, pan to
    /// scroll, long-press drag to select, edit menu to copy).
    var pointer: TerminalPointerConfig? {
        didSet { if pointer != nil, editMenu == nil { installGestures() } }
    }
    private var editMenu: UIEditMenuInteraction?
    private var scrollRemainder: CGFloat = 0
    private var lastPanY: CGFloat = 0
    override var canBecomeFirstResponder: Bool { true }
    var hasText: Bool { false }

    private func installGestures() {
        let menu = UIEditMenuInteraction(delegate: nil)
        addInteraction(menu)
        editMenu = menu
        addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(handleTap(_:))))
        let pan = UIPanGestureRecognizer(target: self, action: #selector(handlePan(_:)))
        pan.maximumNumberOfTouches = 1
        addGestureRecognizer(pan)
        let press = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress(_:)))
        press.minimumPressDuration = 0.35
        addGestureRecognizer(press)
    }

    @objc private func handleTap(_ gesture: UITapGestureRecognizer) {
        pointer?.onActivate()
        pointer?.onSelectionClear()
        becomeFirstResponder()
    }

    @objc private func handlePan(_ gesture: UIPanGestureRecognizer) {
        guard let pointer else { return }
        let y = gesture.translation(in: self).y
        switch gesture.state {
        case .began:
            lastPanY = y
            scrollRemainder = 0
        case .changed:
            // Dragging down reveals older output.
            scrollRemainder += (y - lastPanY) / max(1, pointer.cellSize.height)
            lastPanY = y
            let whole = Int(scrollRemainder.rounded(.towardZero))
            if whole != 0 {
                scrollRemainder -= CGFloat(whole)
                pointer.onScroll(whole)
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
            pointer.onActivate()
            becomeFirstResponder()
            pointer.onSelectionBegin(cell, false)
            pointer.onSelectionExtend(cell)
        case .changed:
            pointer.onSelectionExtend(cell)
        case .ended:
            pointer.onSelectionExtend(cell)
            editMenu?.presentEditMenu(with: UIEditMenuConfiguration(identifier: nil, sourcePoint: location))
        default:
            break
        }
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if action == #selector(copy(_:)) { return pointer?.selectedText()?.isEmpty == false }
        if action == #selector(paste(_:)) { return isActive && UIPasteboard.general.hasStrings }
        return super.canPerformAction(action, withSender: sender)
    }

    override func copy(_ sender: Any?) {
        guard let text = pointer?.selectedText(), !text.isEmpty else { return }
        UIPasteboard.general.string = text
    }

    private static let controlKeyCommands: [UIKeyCommand] = [
        UIKeyCommand(title: "取消", image: nil, action: #selector(escapeKey), input: "\u{1B}", modifierFlags: [], propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "Tab", image: nil, action: #selector(tabKey), input: "\t", modifierFlags: [], propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "上", image: nil, action: #selector(arrowUp), input: "\u{1B}[A", modifierFlags: [], propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "下", image: nil, action: #selector(arrowDown), input: "\u{1B}[B", modifierFlags: [], propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "左", image: nil, action: #selector(arrowLeft), input: "\u{1B}[D", modifierFlags: [], propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "右", image: nil, action: #selector(arrowRight), input: "\u{1B}[C", modifierFlags: [], propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "上翻页", image: nil, action: #selector(pageUp), input: "\u{1B}[5~", modifierFlags: [], propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "下翻页", image: nil, action: #selector(pageDown), input: "\u{1B}[6~", modifierFlags: [], propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "Ctrl-C", image: nil, action: #selector(ctrlC), input: "c", modifierFlags: .control, propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "Ctrl-D", image: nil, action: #selector(ctrlD), input: "d", modifierFlags: .control, propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "Ctrl-Z", image: nil, action: #selector(ctrlZ), input: "z", modifierFlags: .control, propertyList: nil, alternates: [], discoverabilityTitle: nil),
        UIKeyCommand(title: "Ctrl-L", image: nil, action: #selector(ctrlL), input: "l", modifierFlags: .control, propertyList: nil, alternates: [], discoverabilityTitle: nil),
    ]

    private var applicationCursorKeys: Bool {
        (modeBits & KoreTerminalMode.appCursorKeys) != 0
    }

    private var bracketedPaste: Bool {
        (modeBits & KoreTerminalMode.bracketedPaste) != 0
    }

    override func gestureRecognizerShouldBegin(_ gesture: UIGestureRecognizer) -> Bool {
        // Leave vertical drags to an enclosing scroll view when the pane has
        // no history to scroll.
        if gesture is UIPanGestureRecognizer, pointer?.canScroll() == false { return false }
        return super.gestureRecognizerShouldBegin(gesture)
    }

    func insertText(_ text: String) {
        guard isActive, !text.isEmpty else { return }
        if text == "\r" || text == "\n" {
            onInput?(KoreTerminalInput.key(.enter)); return
        }
        if text == "\t" {
            onInput?(KoreTerminalInput.key(.tab)); return
        }
        if text == "\u{1B}" {
            onInput?(KoreTerminalInput.key(.escape)); return
        }
        onInput?(KoreTerminalInput.paste(text, bracketed: bracketedPaste))
    }

    func deleteBackward() {
        guard isActive else { return }
        onInput?(KoreTerminalInput.key(.backspace))
    }

    override var keyCommands: [UIKeyCommand]? {
        Self.controlKeyCommands
    }

    private func send(_ key: KoreTerminalKey) {
        onInput?(KoreTerminalInput.key(key, applicationCursorKeys: applicationCursorKeys))
    }

    @objc private func arrowUp() { send(.arrowUp) }
    @objc private func arrowDown() { send(.arrowDown) }
    @objc private func arrowLeft() { send(.arrowLeft) }
    @objc private func arrowRight() { send(.arrowRight) }
    @objc private func pageUp() { send(.pageUp) }
    @objc private func pageDown() { send(.pageDown) }
    @objc private func escapeKey() { send(.escape) }
    @objc private func tabKey() { send(.tab) }
    @objc private func ctrlC() { onInput?(KoreTerminalInput.key(.character("c"), control: true)) }
    @objc private func ctrlD() { onInput?(KoreTerminalInput.key(.character("d"), control: true)) }
    @objc private func ctrlZ() { onInput?(KoreTerminalInput.key(.character("z"), control: true)) }
    @objc private func ctrlL() { onInput?(KoreTerminalInput.key(.character("l"), control: true)) }

    override func paste(_ sender: Any?) {
        guard isActive, let text = UIPasteboard.general.string, !text.isEmpty else { return }
        onInput?(KoreTerminalInput.paste(text, bracketed: bracketedPaste))
    }
}
#endif
