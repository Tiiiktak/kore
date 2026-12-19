import Foundation
import KoreProtocol

/// The input-method state behind a terminal's text input view, shared by
/// the macOS `NSTextInputClient` and iOS `UITextInput` adapters so the
/// composition rules can be tested without a window. It follows Ghostty's
/// `SurfaceView` (macOS):
///
/// - Marked text (an IME preedit, or a pending dead key) is never sent to
///   the PTY; it is shown as an overlay through `.preedit`.
/// - Text committed while a composition was open (an IME candidate, a
///   dead key's character) is sent as its own key event with no physical
///   key, no modifiers and no unshifted character, which every encoder
///   mode writes as plain text. The key that committed it (Enter, Space,
///   a digit picking a candidate, Tab) is not sent, so kitty report-all
///   cannot turn it into `CSI 13 u` and lose the text. Only an arrow is
///   sent after the text, as Ghostty replays it: Up, Down and Right
///   always, Left only with a modifier (Korean input methods commit on an
///   arrow and leave the caret in place for a plain Left). This is
///   Ghostty's `committedTextAction` / `shouldReplayCommittedPreeditKey`.
/// - Text committed with no composition open (plain layout typing,
///   Option-composed characters) goes through the encoder as the key's
///   text. Text committed outside a key (a candidate picked with the
///   mouse, dictation, the iOS software keyboard) is sent as typed text.
///   None of it is ever a bracketed paste.
/// - A key that changed or ended a composition without committing text
///   (Backspace inside a Japanese preedit, Escape cancelling it) is
///   encoded as composing, which sends nothing.
public final class KoreTextInputComposer {
    public enum Output: Equatable, Sendable {
        /// Encode and send this key.
        case key(KoreKeyEvent)
        /// Send committed text as typed.
        case text(String)
        /// Show this marked text at the cursor (empty hides it); `caret` is
        /// the insertion point in Characters.
        case preedit(String, caret: Int?)
    }

    public var output: (Output) -> Void

    /// Marked text, empty when not composing.
    public private(set) var markedText = ""
    /// Selection inside the marked text, in UTF-16 units.
    public private(set) var markedSelection = NSRange(location: 0, length: 0)

    /// Text committed during the current key; nil outside a key.
    private var accumulator: [String]?
    private var markedBeforeKey = false

    public init(output: @escaping (Output) -> Void = { _ in }) {
        self.output = output
    }

    public var hasMarkedText: Bool { !markedText.isEmpty }
    public var isHandlingKey: Bool { accumulator != nil }

    /// The marked range in UTF-16 units; `NSNotFound` when there is none.
    public var markedRange: NSRange {
        hasMarkedText ? NSRange(location: 0, length: (markedText as NSString).length)
            : NSRange(location: NSNotFound, length: 0)
    }

    // MARK: Keys

    /// Call before handing a key-down to the input method.
    public func beginKey() {
        accumulator = []
        markedBeforeKey = hasMarkedText
    }

    /// Call after the input method has seen the key. `event` is the key as
    /// pressed, with the text the layout types for it. Returns whether
    /// anything was offered to the encoder unconsumed (false when the key
    /// only took part in a composition).
    @discardableResult
    public func endKey(_ event: KoreKeyEvent) -> Bool {
        let committed = accumulator ?? []
        accumulator = nil
        let wasComposing = markedBeforeKey
        markedBeforeKey = false
        let composing = hasMarkedText || wasComposing
        if wasComposing, !committed.isEmpty {
            for text in committed where !Self.isControlInput(text, composing: composing) {
                output(.key(Self.committedText(text, action: event.action)))
            }
            if Self.replaysAfterCommit(event) {
                var key = event
                key.composing = false
                key.text = ""
                output(.key(key))
            }
            return true
        }
        if !committed.isEmpty {
            for text in committed where !Self.isControlInput(text, composing: composing) {
                var key = event
                key.composing = false
                // The encoder drops control characters and works from the key.
                key.text = KoreKeyEvent.typedText(text)
                output(.key(key))
            }
            return true
        }
        var key = event
        key.composing = hasMarkedText || wasComposing
        output(.key(key))
        return !key.composing
    }

    /// Committed text as Ghostty's `committedTextAction` sends it: a key
    /// event with no physical key, modifiers or unshifted character, which
    /// the encoder writes as the text in every mode.
    public static func committedText(_ text: String, action: KoreKeyAction = .press) -> KoreKeyEvent {
        KoreKeyEvent(action: action == .release ? .press : action, key: .unidentified, text: text, unshiftedCodepoint: 0)
    }

    /// A lone C0 control character typed while composing belongs to the
    /// input method (Ghostty's `shouldSuppressComposingControlInput`).
    static func isControlInput(_ text: String, composing: Bool) -> Bool {
        guard composing, text.unicodeScalars.count == 1, let scalar = text.unicodeScalars.first else { return false }
        return scalar.value < 0x20
    }

    /// Keys Ghostty's macOS view sends again after they committed a
    /// composition (`shouldReplayCommittedPreeditKey`).
    static func replaysAfterCommit(_ event: KoreKeyEvent) -> Bool {
        guard event.action != .release else { return false }
        switch event.key {
        case .arrowUp, .arrowDown, .arrowRight: return true
        // Korean input methods leave the caret in place for a plain Left.
        case .arrowLeft: return !event.modifiers.core.isEmpty
        default: return false
        }
    }

    /// Forgets the key begun with `beginKey` without sending anything:
    /// the key switched the input source (Ghostty drops such keys).
    public func abandonKey() {
        accumulator = nil
        markedBeforeKey = false
    }

    /// The grid cell of the caret `utf16Offset` units into the marked
    /// text, laid out as the renderer draws the preedit
    /// (`KoreOverlayBuilder.preeditLayout`: shifted left to fit the row,
    /// wide characters on two cells), so candidate windows open where the
    /// text is.
    public static func caretCell(markedText: String, utf16Offset: Int, cursor: KoreGridPoint, cols: Int) -> KoreGridPoint {
        let cols = max(1, cols)
        guard !markedText.isEmpty else { return KoreGridPoint(row: cursor.row, col: min(max(0, cursor.col), cols - 1)) }
        let cells = KoreOverlayBuilder.preeditLayout(
            KorePreedit(text: markedText, cursorCol: cursor.col, cursorRow: cursor.row), cols: cols)
        let index = characterOffset(utf16: max(0, utf16Offset), in: markedText)
        let col: Int
        if index < cells.count {
            col = cells[index].col
        } else if let last = cells.last {
            col = min(last.col + last.span, cols - 1)
        } else {
            col = min(max(0, cursor.col), cols - 1)
        }
        return KoreGridPoint(row: cursor.row, col: col)
    }

    // MARK: Input method callbacks

    /// `insertText`: commits `text`, replacing any marked text.
    public func insertText(_ text: String) {
        let hadMarked = hasMarkedText
        clearMarked()
        if hadMarked { output(.preedit("", caret: nil)) }
        guard !text.isEmpty else { return }
        if accumulator != nil {
            accumulator?.append(text)
        } else {
            output(.text(text))
        }
    }

    /// `setMarkedText`: replaces the marked text; empty text ends the
    /// composition without committing anything.
    public func setMarkedText(_ text: String, selectedRange: NSRange) {
        markedText = text
        let length = (text as NSString).length
        let location = selectedRange.location == NSNotFound ? length : min(max(0, selectedRange.location), length)
        markedSelection = NSRange(location: location, length: min(max(0, selectedRange.length), length - location))
        output(.preedit(text, caret: hasMarkedText ? Self.characterOffset(utf16: location, in: text) : nil))
    }

    /// `unmarkText`. macOS input methods commit through `insertText` and
    /// then unmark, so the text is dropped there (`commit: false`, as in
    /// Ghostty); UIKit commits the marked text by unmarking it.
    public func unmarkText(commit: Bool) {
        guard hasMarkedText else { return }
        let text = markedText
        clearMarked()
        output(.preedit("", caret: nil))
        if commit { insertText(text) }
    }

    /// Drops the composition without committing (focus lost, pane hidden).
    public func discardMarkedText() {
        unmarkText(commit: false)
    }

    private func clearMarked() {
        markedText = ""
        markedSelection = NSRange(location: 0, length: 0)
    }

    /// The Character offset of a UTF-16 offset, rounding down inside a
    /// grapheme.
    public static func characterOffset(utf16 offset: Int, in text: String) -> Int {
        var count = 0
        var units = 0
        for character in text {
            let width = character.utf16.count
            if units + width > offset { break }
            units += width
            count += 1
        }
        return count
    }
}
