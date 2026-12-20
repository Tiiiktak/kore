#if DEBUG && os(macOS)
import AppKit
import KoreWorkbench

/// Key-binding drill for Debug builds: launch with
/// `-KoreKeyDrill "cmd+/ cmd+/ cmd+d cmd+alt+left"` (command line only).
/// Once connected it queues each chord as a real key-down through
/// `NSApp.postEvent`, so it runs through the event monitor, the router and
/// the action like a typed key, and appends what happened to
/// `/tmp/kore-key-drill.log`. `-KoreKeyDrillPause 1.5` sets the seconds
/// between keys (a screenshot fits in between).
@MainActor
enum KoreKeyDrill {
    static let logPath = "/tmp/kore-key-drill.log"

    static func runIfRequested(model: WorkspaceModel) {
        let args = ProcessInfo.processInfo.arguments
        guard let i = args.firstIndex(of: "-KoreKeyDrill"), i + 1 < args.count else { return }
        let chords = args[i + 1].split(separator: " ").map(String.init)
        let pause = args.firstIndex(of: "-KoreKeyDrillPause").flatMap { j in
            j + 1 < args.count ? Double(args[j + 1]) : nil
        } ?? 1.5
        try? "".write(toFile: logPath, atomically: true, encoding: .utf8)
        Task {
            for _ in 0..<60 where !(model.connected && model.selectedBlock != nil) {
                try? await Task.sleep(nanoseconds: 500_000_000)
            }
            log("start connected=\(model.connected) selected=\(model.selectedBlock ?? "nil")")
            try? await Task.sleep(nanoseconds: UInt64(pause * 1e9))
            for chord in chords {
                post(chord)
                try? await Task.sleep(nanoseconds: UInt64(pause * 1e9))
                log("after \(chord): selected=\(model.selectedBlock ?? "nil") tabs=\(model.tabOrder.count) panes=\(model.selectedWindowPaneCount) zoom=\(model.effectiveZoomedBlock ?? "nil") sidebar=\(WorkspaceActions.shared.shell?.sidebarVisible == true) palette=\(WorkspaceActions.shared.shell?.paletteVisible == true) font=\(WorkspaceActions.shared.shell?.fontSizeOffset ?? 0)")
            }
            log("done")
        }
    }

    static func log(_ line: String) {
        guard let handle = FileHandle(forWritingAtPath: logPath) else { return }
        handle.seekToEndOfFile()
        handle.write(Data((line + "\n").utf8))
        try? handle.close()
    }

    /// US virtual key codes for the keys the drill can press.
    private static let keyCodes: [String: UInt16] = {
        var map: [String: UInt16] = [
            "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11, "q": 12,
            "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23,
            "=": 24, "9": 25, "7": 26, "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32, "[": 33, "i": 34,
            "p": 35, "l": 37, "j": 38, "'": 39, "k": 40, ";": 41, "\\": 42, ",": 43, "/": 44, "n": 45, "m": 46,
            ".": 47, "`": 50,
            "enter": 36, "tab": 48, "space": 49, "backspace": 51, "esc": 53,
            "left": 123, "right": 124, "down": 125, "up": 126,
            "home": 115, "end": 119, "pageup": 116, "pagedown": 121,
        ]
        map["return"] = 36
        return map
    }()

    private static func post(_ spelling: String) {
        guard let chord = KoreKeyChord(spelling) else { log("bad chord \(spelling)"); return }
        let name: String
        switch chord.key {
        case .character(let c): name = String(c)
        case .named(let n): name = n.rawValue
        default: log("unsupported \(spelling)"); return
        }
        guard let code = keyCodes[name], let window = WorkspaceActions.shared.shell?.window else {
            log("no key code or window for \(spelling)"); return
        }
        var flags: NSEvent.ModifierFlags = []
        if chord.modifiers.contains(.cmd) { flags.insert(.command) }
        if chord.modifiers.contains(.shift) { flags.insert(.shift) }
        if chord.modifiers.contains(.alt) { flags.insert(.option) }
        if chord.modifiers.contains(.ctrl) { flags.insert(.control) }
        let ignoring = name.count == 1 ? name : ""
        let characters = chord.modifiers.contains(.shift) ? ignoring.uppercased() : ignoring
        for type in [NSEvent.EventType.keyDown, .keyUp] {
            guard let event = NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags,
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: window.windowNumber, context: nil,
                                               characters: characters, charactersIgnoringModifiers: ignoring,
                                               isARepeat: false, keyCode: code) else { continue }
            NSApp.postEvent(event, atStart: false)
        }
        log("posted \(spelling)")
    }
}
#endif
