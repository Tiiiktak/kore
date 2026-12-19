#if DEBUG && os(macOS)
import AppKit
import Carbon
import KoreProtocol

/// Keyboard drill for Debug builds only: launch with the argument
/// `-KoreInputSelfTest YES` (read from the command line, never from
/// UserDefaults, so `defaults write` cannot arm it). Once connected it
/// splits the selected pane, so it types only into a block it created
/// itself, and refuses to run if focus is anywhere else. It types through
/// the real event path (`NSWindow.sendEvent`, `keyDown`,
/// `interpretKeyEvents`), drives an input-method composition on the live
/// `NSTextInputClient` so the preedit overlay can be screenshotted, logs
/// each step with a `[kore-input]` prefix, and closes its block.
///
/// Real input methods need a person at the keyboard; this covers the
/// view's side of the protocol end to end.
@MainActor
enum KoreInputSelfTest {
    static func isRequested(_ arguments: [String] = ProcessInfo.processInfo.arguments) -> Bool {
        guard let index = arguments.firstIndex(of: "-KoreInputSelfTest"), index + 1 < arguments.count else { return false }
        return ["yes", "1", "true"].contains(arguments[index + 1].lowercased())
    }

    static func runIfRequested(model: WorkspaceModel) {
        guard isRequested() else { return }
        Task { await run(model: model) }
    }

    private static func log(_ message: String) {
        NSLog("[kore-input] %@", message)
    }

    private static func pause(_ seconds: Double) async {
        try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
    }

    /// The focused terminal input view, only if it types into `blockID`.
    private static func focusedInputView(blockID: String) -> TerminalInputNSView? {
        for window in NSApp.windows {
            if let view = window.firstResponder as? TerminalInputNSView, view.isActive, view.blockID == blockID,
               view.keyboard?.cursorCell() != nil {
                return view
            }
        }
        return nil
    }

    /// The block every key must go to; set once the self-test made it.
    private static var target: String?

    private static func send(_ view: TerminalInputNSView, keyCode: UInt16, characters: String,
                             ignoring: String? = nil, flags: NSEvent.ModifierFlags = []) {
        guard let window = view.window, let target, view.blockID == target, window.firstResponder === view else {
            log("FAIL refusing to type: focus left the self-test block")
            return
        }
        for type in [NSEvent.EventType.keyDown, .keyUp] {
            guard let event = NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags,
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: window.windowNumber, context: nil,
                                               characters: characters,
                                               charactersIgnoringModifiers: ignoring ?? characters,
                                               isARepeat: false, keyCode: keyCode) else { continue }
            window.sendEvent(event)
        }
    }

    private static let usKeys: [Character: (UInt16, Bool)] = {
        var map: [Character: (UInt16, Bool)] = [:]
        let plain: [(Character, UInt16)] = [
            ("a", 0), ("s", 1), ("d", 2), ("f", 3), ("h", 4), ("g", 5), ("z", 6), ("x", 7), ("c", 8), ("v", 9),
            ("b", 11), ("q", 12), ("w", 13), ("e", 14), ("r", 15), ("y", 16), ("t", 17), ("1", 18), ("2", 19),
            ("3", 20), ("4", 21), ("6", 22), ("5", 23), ("=", 24), ("9", 25), ("7", 26), ("-", 27), ("8", 28),
            ("0", 29), ("o", 31), ("u", 32), ("i", 34), ("p", 35), ("l", 37), ("j", 38), ("'", 39), ("k", 40),
            (";", 41), (",", 43), ("/", 44), ("n", 45), ("m", 46), (".", 47), (" ", 49),
        ]
        for (character, code) in plain { map[character] = (code, false) }
        let shifted: [(Character, UInt16)] = [("$", 21), ("(", 25), (")", 29), ("+", 24), ("*", 28), ("_", 27)]
        for (character, code) in shifted { map[character] = (code, true) }
        return map
    }()

    private static func type(_ view: TerminalInputNSView, _ text: String) {
        for character in text {
            guard let (code, shift) = usKeys[character] else { log("no key for \(character)"); continue }
            send(view, keyCode: code, characters: String(character), flags: shift ? .shift : [])
        }
    }

    private static func inputSource() -> String {
        guard let source = TISCopyCurrentKeyboardInputSource()?.takeRetainedValue(),
              let pointer = TISGetInputSourceProperty(source, kTISPropertyInputSourceID) else { return "?" }
        return Unmanaged<CFString>.fromOpaque(pointer).takeUnretainedValue() as String
    }

    private static func run(model: WorkspaceModel) async {
        // Wait for the workspace, then make a block of our own to type into.
        for _ in 0..<300 where !(model.connected && model.selectedBlock != nil && !model.busy) { await pause(0.1) }
        guard model.connected, let original = model.selectedBlock else { log("FAIL not connected"); return }
        await model.split(block: original, direction: "right")
        guard let created = model.selectedBlock, created != original else { log("FAIL could not create a block"); return }
        log("created \(created) to type into")
        defer { Task { @MainActor in await model.closeBlock(created); log("closed \(created)") } }
        var view: TerminalInputNSView?
        for _ in 0..<200 {
            view = focusedInputView(blockID: created)
            if view != nil { break }
            await pause(0.1)
        }
        guard let view else { log("FAIL refusing to type: focus is not on the block the self-test created"); return }
        target = created
        // The input method context follows the active app's key window.
        NSApp.activate()
        view.window?.makeKeyAndOrderFront(nil)
        await pause(0.5)
        let source = inputSource()
        log("start: input source \(source)")
        // An input method would compose these letters; type only through
        // a keyboard layout.
        let layoutOnly = source.hasPrefix("com.apple.keylayout.")
        if layoutOnly {
            type(view, "echo kore-key-$((40+2))")
            send(view, keyCode: 36, characters: "\r")
            await pause(0.6)
            log("typed 'echo kore-key-$((40+2))' + Return through keyDown")
            send(view, keyCode: 126, characters: "\u{F700}", flags: [.numericPad, .function])
            await pause(0.3)
            send(view, keyCode: 36, characters: "\r")
            await pause(0.6)
            log("Up + Return through keyDown")
            // Dead key: Option-e, then e.
            send(view, keyCode: 14, characters: "´", ignoring: "e", flags: .option)
            log("after Option-e: hasMarkedText=\(view.hasMarkedText()) marked='\(view.composer.markedText)'")
            send(view, keyCode: 14, characters: "e")
            log("after e: hasMarkedText=\(view.hasMarkedText())")
            await pause(0.3)
        } else {
            log("skipping layout typing: an input method is selected")
        }

        // A pinyin composition on the live NSTextInputClient.
        type(view, "echo ")
        await pause(0.3)
        view.setMarkedText("zhong'wen", selectedRange: NSRange(location: 9, length: 0),
                           replacementRange: NSRange(location: NSNotFound, length: 0))
        await pause(0.2)
        view.setMarkedText("中文", selectedRange: NSRange(location: 2, length: 0),
                           replacementRange: NSRange(location: NSNotFound, length: 0))
        let rect = view.firstRect(forCharacterRange: NSRange(location: 0, length: 0), actualRange: nil)
        let cursor = view.keyboard?.cursorCell()
        log("PREEDIT shown: marked=\(view.markedRange()) selected=\(view.selectedRange()) cursor=\(cursor.map { "\($0.row),\($0.col)" } ?? "?") firstRect(screen)=\(NSStringFromRect(rect)) window=\(NSStringFromRect(view.window?.frame ?? .zero))")
        await pause(4)
        view.insertText("中文", replacementRange: NSRange(location: NSNotFound, length: 0))
        view.unmarkText()
        log("committed '中文': hasMarkedText=\(view.hasMarkedText())")
        type(view, " kore-ime-$((40+2))")
        send(view, keyCode: 36, characters: "\r")
        await pause(1)
        log("DONE")
    }
}
#endif
