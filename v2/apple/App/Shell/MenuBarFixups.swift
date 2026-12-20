#if os(macOS)
import AppKit

/// The parts of Rex's menu bar SwiftUI's `Commands` can't express, applied
/// to AppKit's main menu and re-applied whenever SwiftUI rebuilds it:
///
/// - Edit > Paste and Match Style ⌥⇧⌘V between Paste and Delete. It sends
///   AppKit's `pasteAsPlainText:`, so it is enabled in text fields and
///   disabled over the terminal, as in Rex.
/// - No leading, trailing or doubled separators (empty command groups
///   leave them behind, e.g. four after File > Close Window).
/// - The Help menu is the app's help menu, so macOS adds its Search field.
///
/// Window tabbing (Show Tab Bar, Show All Tabs, Merge All Windows) is
/// turned off in `install()`; Rex has none of those items.
@MainActor
final class MenuBarFixups {
    static let shared = MenuBarFixups()

    private var observers: [NSObjectProtocol] = []
    private var scheduled = false
    private var applying = false

    /// Call once at launch, before the first window opens.
    func install() {
        NSWindow.allowsAutomaticWindowTabbing = false
        guard observers.isEmpty else { return }
        let center = NotificationCenter.default
        for name in [NSMenu.didAddItemNotification, NSMenu.didRemoveItemNotification, NSMenu.didChangeItemNotification] {
            observers.append(center.addObserver(forName: name, object: nil, queue: .main) { _ in
                MainActor.assumeIsolated { MenuBarFixups.shared.schedule() }
            })
        }
        // AppKit validates the item only when its menu opens; keep its
        // stored state current too, so the accessibility tree and the key
        // equivalent agree with what the menu shows.
        observers.append(center.addObserver(forName: NSApplication.didUpdateNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { MenuBarFixups.shared.refreshPasteAndMatchStyle() }
        })
        schedule()
    }

    private weak var pasteAndMatchStyleItem: NSMenuItem?

    private func refreshPasteAndMatchStyle() {
        guard let item = pasteAndMatchStyleItem else { return }
        let enabled = PasteAndMatchStyleTarget.shared.validateMenuItem(item)
        if item.isEnabled != enabled { item.isEnabled = enabled }
    }

    private func schedule() {
        guard !applying, !scheduled else { return }
        scheduled = true
        DispatchQueue.main.async {
            MainActor.assumeIsolated {
                MenuBarFixups.shared.scheduled = false
                MenuBarFixups.shared.apply()
            }
        }
    }

    func apply() {
        guard let main = NSApp.mainMenu else { return }
        applying = true
        defer { applying = false }
        for top in main.items {
            guard let menu = top.submenu else { continue }
            if top.title == "Edit" { addPasteAndMatchStyle(to: menu) }
            if top.title == "Help" {
                if NSApp.helpMenu !== menu { NSApp.helpMenu = menu }
                continue
            }
            tidySeparators(menu)
        }
    }

    private static let pasteAndMatchStyle = "Paste and Match Style"

    private func addPasteAndMatchStyle(to menu: NSMenu) {
        if let existing = menu.items.first(where: { $0.title == Self.pasteAndMatchStyle }) {
            pasteAndMatchStyleItem = existing
            return
        }
        guard let paste = menu.items.firstIndex(where: { $0.action == #selector(NSText.paste(_:)) || $0.title == "Paste" })
        else { return }
        let item = NSMenuItem(title: Self.pasteAndMatchStyle,
                              action: #selector(PasteAndMatchStyleTarget.pasteAsPlainText(_:)), keyEquivalent: "v")
        item.keyEquivalentModifierMask = [.command, .option, .shift]
        item.target = PasteAndMatchStyleTarget.shared
        menu.insertItem(item, at: paste + 1)
        pasteAndMatchStyleItem = item
        refreshPasteAndMatchStyle()
    }

    /// Removes separators at the ends of a top-level menu and next to
    /// another separator, counting only visible items. Submenus are left
    /// alone: the system's (Move & Resize) use separators as section
    /// breaks, as in Rex.
    ///
    /// They are hidden rather than removed: SwiftUI owns the items, and
    /// the accessibility tree keeps removed ones until the menu reopens.
    private func tidySeparators(_ menu: NSMenu) {
        var hide = Set<ObjectIdentifier>()
        var sawContent = false
        var pending: NSMenuItem?
        for item in menu.items {
            if item.isSeparatorItem {
                if !sawContent || pending != nil { hide.insert(ObjectIdentifier(item)) } else { pending = item }
            } else if !item.isHidden {
                sawContent = true
                pending = nil
            }
        }
        if let pending { hide.insert(ObjectIdentifier(pending)) }
        for item in menu.items where item.isSeparatorItem {
            let hidden = hide.contains(ObjectIdentifier(item))
            if item.isHidden != hidden { item.isHidden = hidden }
        }
    }
}

/// Paste and Match Style for text fields only: the terminal has no styled
/// paste, and Rex disables the item while a pane has the keyboard.
@MainActor
final class PasteAndMatchStyleTarget: NSObject, NSMenuItemValidation {
    static let shared = PasteAndMatchStyleTarget()

    private var textView: NSTextView? { NSApp.keyWindow?.firstResponder as? NSTextView }

    @objc func pasteAsPlainText(_ sender: Any?) { textView?.pasteAsPlainText(sender) }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        guard let textView, textView.isEditable else { return false }
        return NSPasteboard.general.canReadObject(forClasses: [NSString.self], options: nil)
    }
}
#endif
