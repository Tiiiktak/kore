import Foundation

/// Back/Forward navigation history stack for the Settings window sidebar
/// (mirrors Rex's `SettingsNavigationHistory`).
public struct KoreSettingsNavigationHistory: Sendable, Equatable {
    public private(set) var backStack: [KoreSettingsTab] = []
    public private(set) var current: KoreSettingsTab
    public private(set) var forwardStack: [KoreSettingsTab] = []

    public init(initial: KoreSettingsTab = .general) {
        self.current = initial
    }

    public var canGoBack: Bool { !backStack.isEmpty }
    public var canGoForward: Bool { !forwardStack.isEmpty }

    public mutating func navigate(to tab: KoreSettingsTab) {
        guard tab != current else { return }
        backStack.append(current)
        current = tab
        forwardStack.removeAll()
    }

    @discardableResult
    public mutating func goBack() -> KoreSettingsTab? {
        guard let previous = backStack.popLast() else { return nil }
        forwardStack.append(current)
        current = previous
        return current
    }

    @discardableResult
    public mutating func goForward() -> KoreSettingsTab? {
        guard let next = forwardStack.popLast() else { return nil }
        backStack.append(current)
        current = next
        return current
    }
}
