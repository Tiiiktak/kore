import Foundation
import QuartzCore
import KoreTerminalCore
#if canImport(AppKit)
import AppKit
#endif

/// Calls `onFrame` on the next display refresh after `requestFrame()`, at
/// most once per refresh, and stays idle otherwise.
///
/// On macOS the link follows the screen of the app's key or main window and
/// is rebuilt when screens change (a display unplugged, the lid closed, a
/// resolution change), so frames never stop because the link's screen went
/// away. With no screen at all (headless) frames are delivered on the next
/// main-queue turn.
@MainActor
final class DisplayFrameClock: KoreFrameScheduler {
    var onFrame: (() -> Void)?
    private var link: CADisplayLink?
    private var observers: [NSObjectProtocol] = []
    private var pending = false

    init() {
        #if canImport(AppKit)
        let center = NotificationCenter.default
        let rebind: @Sendable (Notification) -> Void = { [weak self] _ in
            MainActor.assumeIsolated { self?.rebind() }
        }
        observers = [
            center.addObserver(forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main, using: rebind),
            center.addObserver(forName: NSWindow.didChangeScreenNotification, object: nil, queue: .main, using: rebind),
        ]
        #endif
    }

    isolated deinit {
        link?.invalidate()
        for observer in observers { NotificationCenter.default.removeObserver(observer) }
    }

    func requestFrame() {
        pending = true
        if link == nil {
            link = makeLink()
            link?.add(to: .main, forMode: .common)
        }
        guard let link else {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.pending else { return }
                self.tick()
            }
            return
        }
        link.isPaused = false
    }

    func invalidate() {
        pending = false
        link?.invalidate()
        link = nil
    }

    fileprivate func tick() {
        pending = false
        link?.isPaused = true
        onFrame?()
    }

    /// Drops the link so the next request binds to the current screen, and
    /// re-requests a frame that was waiting on the old one.
    private func rebind() {
        let wasPending = pending
        link?.invalidate()
        link = nil
        if wasPending { requestFrame() }
    }

    private func makeLink() -> CADisplayLink? {
        let target = DisplayFrameTarget(clock: self)
        #if canImport(AppKit)
        let window = NSApp.keyWindow ?? NSApp.mainWindow ?? NSApp.windows.first { $0.isVisible }
        guard let screen = window?.screen ?? NSScreen.main else { return nil }
        return screen.displayLink(target: target, selector: #selector(DisplayFrameTarget.step(_:)))
        #else
        return CADisplayLink(target: target, selector: #selector(DisplayFrameTarget.step(_:)))
        #endif
    }
}

/// The display link retains its target; this breaks the cycle.
private final class DisplayFrameTarget: NSObject {
    weak var clock: DisplayFrameClock?

    init(clock: DisplayFrameClock) {
        self.clock = clock
    }

    @objc func step(_ link: CADisplayLink) {
        MainActor.assumeIsolated {
            guard let clock else { link.invalidate(); return }
            clock.tick()
        }
    }
}
