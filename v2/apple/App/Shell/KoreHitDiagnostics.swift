#if DEBUG && os(macOS)
import AppKit

/// Debug-only: launch with `-KoreHitDiagnostics YES` to log, for every left
/// mouse-down, the view AppKit hit-tests from the window's frame view and
/// each ancestor's `mouseDownCanMoveWindow`. This is how the title bar
/// band's window-drag claim was traced.
@MainActor
enum KoreHitDiagnostics {
    private static var monitor: Any?

    static func note(_ text: String) {
        guard let handle = FileHandle(forWritingAtPath: "/tmp/kore-hit.log") else { return }
        handle.seekToEndOfFile(); handle.write(Data("[note] \(text)\n".utf8)); try? handle.close()
    }

    static func installIfRequested(_ arguments: [String] = ProcessInfo.processInfo.arguments) {
        guard monitor == nil, let index = arguments.firstIndex(of: "-KoreHitDiagnostics"),
              index + 1 < arguments.count, ["yes", "1", "true"].contains(arguments[index + 1].lowercased()) else { return }
        FileManager.default.createFile(atPath: "/tmp/kore-hit.log", contents: Data("installed\n".utf8))
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseUp, .leftMouseDragged]) { event in
            if event.type != .leftMouseDown { note("\(event.type == .leftMouseUp ? "up" : "drag") \(NSStringFromPoint(event.locationInWindow))"); return event }
            if let window = event.window, let frame = window.contentView?.superview {
                let point = frame.convert(event.locationInWindow, from: nil)
                var lines: [String] = []
                for sub in frame.subviews {
                    let p2 = sub.superview!.convert(point, to: sub.superview)
                    let hit = sub.hitTest(p2)
                    lines.append("  sub \(type(of: sub)) frame=\(sub.frame) hit=\(hit.map { "\(type(of: $0)) move=\($0.mouseDownCanMoveWindow)" } ?? "nil")")
                }
                var view = frame.hitTest(point)
                while let current = view {
                    lines.append("\(type(of: current)) move=\(current.mouseDownCanMoveWindow) frame=\(current.frame)")
                    view = current.superview
                }
                let text = "[kore-hit] at \(NSStringFromPoint(event.locationInWindow)) (y from top \(Int(window.frame.height - event.locationInWindow.y)))\n  " + lines.joined(separator: "\n  ") + "\n"
                if let handle = FileHandle(forWritingAtPath: "/tmp/kore-hit.log") ?? {
                    FileManager.default.createFile(atPath: "/tmp/kore-hit.log", contents: nil)
                    return FileHandle(forWritingAtPath: "/tmp/kore-hit.log")
                }() {
                    handle.seekToEndOfFile(); handle.write(Data(text.utf8)); try? handle.close()
                }
            }
            return event
        }
    }
}
#endif
