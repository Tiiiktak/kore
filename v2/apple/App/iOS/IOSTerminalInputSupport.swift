#if os(iOS)
import UIKit
import SwiftUI
import Combine
import GameController
import KoreTerminalCore

/// Per-scene sticky Ctrl latch shared between a scene's active `TerminalInputUIView`,
/// its UIKit `IOSTerminalInputAccessoryView`, and its SwiftUI `IOSKeyboardKeyRowBar`.
@MainActor
final class IOSStickyModifierState: ObservableObject {
    @Published private(set) var isCtrlLatched = false

    init() {}

    func toggleCtrl() {
        isCtrlLatched.toggle()
    }

    func setCtrlLatched(_ latched: Bool) {
        guard isCtrlLatched != latched else { return }
        isCtrlLatched = latched
    }

    /// Returns whether Ctrl was latched and unconditionally clears the latch.
    @discardableResult
    func consumeCtrl() -> Bool {
        let wasLatched = isCtrlLatched
        if wasLatched {
            isCtrlLatched = false
        }
        return wasLatched
    }

    func clear() {
        if isCtrlLatched {
            isCtrlLatched = false
        }
    }

    var activeModifiers: KoreKeyModifiers {
        isCtrlLatched ? .control : []
    }
}

private struct KoreIOSStickyModifiersKey: EnvironmentKey {
    static var defaultValue: IOSStickyModifierState? { nil }
}

extension EnvironmentValues {
    var koreIOSStickyModifiers: IOSStickyModifierState? {
        get { self[KoreIOSStickyModifiersKey.self] }
        set { self[KoreIOSStickyModifiersKey.self] = newValue }
    }
}

/// Tracks software keyboard visibility across the process so newly presented views
/// immediately know whether the keyboard is already on screen.
@MainActor
final class IOSKeyboardObserver: ObservableObject {
    static let shared = IOSKeyboardObserver()

    @Published private(set) var isVisible = false

    private var cancellables: [AnyCancellable] = []

    private init() {
        NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)
            .sink { [weak self] _ in
                self?.isVisible = true
            }
            .store(in: &cancellables)
        NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)
            .sink { [weak self] _ in
                self?.isVisible = false
            }
            .store(in: &cancellables)
    }
}

/// Coordinates UIKit first-responder handoff between `TerminalInputUIView` panes in the
/// same window so focus moves seamlessly on Cmd+], Cmd+Alt+arrows, sidebar taps, and swipes
/// without dropping the software keyboard, losing hardware-keyboard focus, or stealing first
/// responder away from a text field (composer, sidebar search, or modal sheet).
@MainActor
final class IOSTerminalFocusCoordinator {
    static let shared = IOSTerminalFocusCoordinator()

    private struct WeakInputView {
        weak var view: TerminalInputUIView?
    }

    private final class WindowTransferState {
        weak var deactivatedFirstResponder: TerminalInputUIView?
        weak var activatedTarget: TerminalInputUIView?
        var explicitFocusRequested = false
        var allowStealingFromTextInput = false
        var scheduled = false
    }

    private var views: [WeakInputView] = []
    private var transfers: [ObjectIdentifier: WindowTransferState] = [:]

    var isHardwareKeyboardAttached: Bool {
        GCKeyboard.coalesced != nil
    }

    func register(_ view: TerminalInputUIView) {
        views.removeAll { $0.view == nil || $0.view === view }
        views.append(WeakInputView(view: view))
    }

    func unregister(_ view: TerminalInputUIView) {
        views.removeAll { $0.view == nil || $0.view === view }
    }

    /// Called when a pane becomes inactive while still holding first responder.
    func noteDeactivatedFirstResponder(_ view: TerminalInputUIView) {
        guard let window = view.window else {
            DispatchQueue.main.async {
                if !view.isActive, view.isFirstResponder {
                    _ = view.resignFirstResponder()
                }
            }
            return
        }
        let state = transferState(for: window)
        state.deactivatedFirstResponder = view
        scheduleSync(for: window)
    }

    /// Called when a pane becomes active (or mounts into a window while already active).
    func noteActivated(_ view: TerminalInputUIView) {
        guard let window = view.window else { return }
        let state = transferState(for: window)
        state.activatedTarget = view
        if let other = anyOtherFirstResponder(in: window, excluding: view) {
            state.deactivatedFirstResponder = other
        }
        scheduleSync(for: window)
    }

    /// Called on explicit pane switches (sidebar row tap, key command, swipe) to ensure
    /// the newly selected pane claims focus when a previous pane had it or a hardware keyboard
    /// is attached — while never stealing focus away from an active text field or sheet.
    func requestFocusOnActivePane(in window: UIWindow? = nil, forceIfHardwareKeyboard: Bool = true) {
        let targetWindow = window ?? activeKeyWindow
        guard let targetWindow else { return }
        guard !hasPresentedModal(in: targetWindow),
              !hasNonTerminalTextFocus(in: targetWindow) else {
            return
        }
        let hadTerminal = anyTerminalFirstResponder(in: targetWindow) != nil
        if hadTerminal || (forceIfHardwareKeyboard && isHardwareKeyboardAttached) {
            let state = transferState(for: targetWindow)
            state.explicitFocusRequested = true
            scheduleSync(for: targetWindow)
        }
    }

    /// Returns focus to the currently active terminal pane in the given window (e.g. after closing composer).
    func restoreFocusToActivePane(in window: UIWindow?) {
        guard let targetWindow = window ?? activeKeyWindow else { return }
        guard !hasPresentedModal(in: targetWindow) else { return }
        let state = transferState(for: targetWindow)
        state.explicitFocusRequested = true
        state.allowStealingFromTextInput = true
        scheduleSync(for: targetWindow)
    }

    private var activeKeyWindow: UIWindow? {
        UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .first(where: { $0.activationState == .foregroundActive })?
            .windows.first(where: { $0.isKeyWindow })
            ?? UIApplication.shared.connectedScenes
                .compactMap { $0 as? UIWindowScene }
                .flatMap(\.windows)
                .first(where: { $0.isKeyWindow })
    }

    private func transferState(for window: UIWindow) -> WindowTransferState {
        let key = ObjectIdentifier(window)
        if let existing = transfers[key] { return existing }
        let created = WindowTransferState()
        transfers[key] = created
        return created
    }

    private func anyTerminalFirstResponder(in window: UIWindow) -> TerminalInputUIView? {
        views.compactMap(\.view).first { $0.window === window && $0.isFirstResponder }
    }

    private func anyOtherFirstResponder(in window: UIWindow, excluding view: TerminalInputUIView) -> TerminalInputUIView? {
        views.compactMap(\.view).first { $0.window === window && $0 !== view && $0.isFirstResponder }
    }

    private func activeView(in window: UIWindow) -> TerminalInputUIView? {
        views.compactMap(\.view).last { $0.window === window && $0.isActive && !$0.isHidden }
    }

    private func hasPresentedModal(in window: UIWindow) -> Bool {
        if window.rootViewController?.presentedViewController != nil {
            return true
        }
        if let shell = IOSWorkspaceActions.shared.shell(for: window.windowScene), shell.hasPresentedSheet {
            return true
        }
        return false
    }

    private func currentFirstResponder(in view: UIView) -> UIView? {
        if view.isFirstResponder { return view }
        for subview in view.subviews {
            if let found = currentFirstResponder(in: subview) {
                return found
            }
        }
        return nil
    }

    private func hasNonTerminalTextFocus(in window: UIWindow) -> Bool {
        if let responder = currentFirstResponder(in: window), !(responder is TerminalInputUIView) {
            return true
        }
        if let shell = IOSWorkspaceActions.shared.shell(for: window.windowScene),
           shell.isComposerFocused || shell.isSearchFocused {
            return true
        }
        return false
    }

    private func scheduleSync(for window: UIWindow) {
        let key = ObjectIdentifier(window)
        let state = transferState(for: window)
        guard !state.scheduled else { return }
        state.scheduled = true
        DispatchQueue.main.async { [weak self, weak window] in
            guard let self else { return }
            let pending = self.transfers.removeValue(forKey: key)
            self.views.removeAll { $0.view == nil }
            guard let window, let pending else { return }

            let outgoing = pending.deactivatedFirstResponder
            let currentFR = self.currentFirstResponder(in: window)
            let currentIsTerminalOrNil = (currentFR == nil) || (currentFR is TerminalInputUIView)
            let hadTerminalFocus = (outgoing != nil) || (self.anyTerminalFirstResponder(in: window) != nil)
            let modalUp = self.hasPresentedModal(in: window)
            let nonTerminalFocus = !currentIsTerminalOrNil || self.hasNonTerminalTextFocus(in: window)

            if modalUp || (nonTerminalFocus && !pending.allowStealingFromTextInput) {
                if let outgoing, !outgoing.isActive, outgoing.isFirstResponder {
                    _ = outgoing.resignFirstResponder()
                }
                return
            }

            let candidate: TerminalInputUIView?
            if let activated = pending.activatedTarget, activated.window === window, activated.isActive {
                candidate = activated
            } else {
                candidate = self.activeView(in: window)
            }

            let shouldFocusCandidate = hadTerminalFocus
                || pending.explicitFocusRequested
                || (self.isHardwareKeyboardAttached && currentIsTerminalOrNil)

            if let target = candidate, shouldFocusCandidate {
                if !target.isFirstResponder {
                    _ = target.becomeFirstResponder()
                }
                return
            }

            if let outgoing, !outgoing.isActive, outgoing.isFirstResponder {
                _ = outgoing.resignFirstResponder()
            }
        }
    }
}
#endif
