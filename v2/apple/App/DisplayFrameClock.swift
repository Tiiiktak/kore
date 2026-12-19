import Foundation
import QuartzCore
#if canImport(AppKit)
import AppKit
#endif

/// Calls `onFrame` on the next display refresh after `requestFrame()`, at
/// most once per refresh, and stays idle otherwise. Main thread only.
final class DisplayFrameClock {
    var onFrame: (() -> Void)?
    private var link: CADisplayLink?

    deinit { link?.invalidate() }

    func requestFrame() {
        if link == nil {
            link = makeLink()
            link?.add(to: .main, forMode: .common)
        }
        // No screen to drive a link (headless): deliver on the next turn.
        guard let link else {
            DispatchQueue.main.async { [weak self] in self?.onFrame?() }
            return
        }
        link.isPaused = false
    }

    func invalidate() {
        link?.invalidate()
        link = nil
    }

    fileprivate func tick() {
        link?.isPaused = true
        onFrame?()
    }

    private func makeLink() -> CADisplayLink? {
        let target = DisplayFrameTarget(clock: self)
        #if canImport(AppKit)
        guard let screen = NSScreen.main else { return nil }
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
        guard let clock else { link.invalidate(); return }
        clock.tick()
    }
}
