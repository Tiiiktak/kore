#if os(macOS)
import AppKit
import SwiftUI
import KoreWorkbench

/// What a pane's header buttons and context menus can do, with Rex's
/// titles, the live shortcut from the keymap, and whether Kore can run it
/// for that pane now. Every command first focuses its pane, then goes
/// through `WorkspaceActions.perform`, so the header, the menus and the
/// keyboard all run the same code.
enum PaneCommand: CaseIterable {
    case copy, paste
    case splitRight, splitLeft, splitDown, splitUp
    case float, zoom, close
    case resetTerminal, rename, share

    /// The Rex action the command runs (`nil`: no action id).
    var action: String? {
        switch self {
        case .copy: return "pane.copy"
        case .paste: return "pane.paste"
        case .splitRight: return "pane.split.right"
        case .splitLeft: return "pane.split.left"
        case .splitDown: return "pane.split.down"
        case .splitUp: return "pane.split.up"
        case .float: return "pane.float"
        case .zoom: return "pane.zoom"
        case .close: return "pane.close"
        case .rename: return "pane.rename"
        case .resetTerminal: return "pane.reset"
        case .share: return "kore.session.share"
        }
    }

    /// Localized titles for header help text and both context menus (`Shell.strings`).
    @MainActor func title(zoomed: Bool = false, floating: Bool = false) -> String {
        switch self {
        case .copy: return ShellL10n.tr("panel.context.copy")
        case .paste: return ShellL10n.tr("panel.context.paste")
        case .splitRight: return ShellL10n.tr("panel.context.split_right")
        case .splitLeft: return ShellL10n.tr("panel.context.split_left")
        case .splitDown: return ShellL10n.tr("panel.context.split_down")
        case .splitUp: return ShellL10n.tr("panel.context.split_up")
        case .float: return floating ? ShellL10n.tr("panel.context.dock") : ShellL10n.tr("panel.context.float")
        case .zoom: return zoomed ? ShellL10n.tr("panel.context.restore") : ShellL10n.tr("panel.context.zoom")
        case .close: return ShellL10n.tr("panel.context.close")
        case .resetTerminal: return ShellL10n.tr("panel.context.reset_terminal")
        case .rename: return ShellL10n.tr("panel.context.rename")
        case .share: return ShellL10n.tr("panel.context.share")
        }
    }

    /// "Split Right (⌘D)", as Rex's header help shows it.
    @MainActor func help(zoomed: Bool = false, floating: Bool = false) -> String {
        let title = title(zoomed: zoomed, floating: floating)
        guard let shortcut = shortcutLabel else { return title }
        return "\(title) (\(shortcut))"
    }

    @MainActor var shortcutLabel: String? {
        action.flatMap { WorkspaceActions.shared.shortcutLabel($0) }
    }

    /// Whether the command can run for pane `id`. Rex disables Float, Zoom
    /// and Close while the tab has one pane; a floating pane can always be
    /// docked back into the tiled layout.
    @MainActor func isEnabled(for id: String, in model: WorkspaceModel, hasSelection: Bool = false) -> Bool {
        guard model.connected, let block = model.block(id) else { return false }
        let panes = PaneCommand.paneCount(model)
        switch self {
        case .copy: return hasSelection
        case .paste: return NSPasteboard.general.string(forType: .string)?.isEmpty == false
        case .splitRight, .splitLeft, .splitDown, .splitUp: return !model.busy
        case .float: return block.layerKind == .floating || panes >= 2
        case .zoom: return panes >= 2 || model.effectiveZoomedBlock == id
        case .close: return panes >= 2
        case .resetTerminal: return true
        case .rename: return true
        case .share: return true
        }
    }

    /// Focuses pane `id` and runs the command on it.
    @MainActor func perform(on id: String, in model: WorkspaceModel) {
        model.select(block: id)
        switch self {
        case .rename:
            WorkspaceActions.shared.presentRename(blockID: id)
        case .resetTerminal:
            WorkspaceActions.shared.perform("pane.reset")
        case .share:
            WorkspaceActions.shared.perform("kore.session.share")
        default:
            if let action { WorkspaceActions.shared.perform(action) }
        }
    }

    /// Panes in the tab: every block of the shown window, every layer.
    @MainActor static func paneCount(_ model: WorkspaceModel) -> Int { model.selectedWindowPaneCount }

    /// Rex's terminal context menu, top to bottom.
    static let terminalMenu: [PaneCommand?] = [
        .copy, .paste, nil, .splitRight, .splitLeft, .splitDown, .splitUp, .float, .zoom, nil, .share, .resetTerminal, nil, .close,
    ]

    /// Rex's pane header context menu, top to bottom.
    static let headerMenu: [PaneCommand?] = [
        .rename, .share, .resetTerminal, nil, .splitRight, .splitDown, nil, .float, .zoom, nil, .close,
    ]
}

/// The pane header's right-click menu (SwiftUI `.contextMenu` content).
struct PaneHeaderMenu: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String

    var body: some View {
        let zoomed = model.effectiveZoomedBlock == id
        let floating = model.block(id)?.layerKind == .floating
        let cwd = PaneTitle.cwd(model.block(id)) ?? "~"
        ForEach(Array(PaneCommand.headerMenu.enumerated()), id: \.offset) { _, command in
            if let command {
                Button(command.title(zoomed: zoomed, floating: floating)) { command.perform(on: id, in: model) }
                    .disabled(!command.isEnabled(for: id, in: model))
            } else {
                Divider()
            }
        }
        Divider()
        Menu(ShellL10n.tr("panel.menu.add_panel")) {
            Button(ShellL10n.tr("panel.action.split_right_file")) {
                Task { _ = await model.splitBlock(id, direction: .horizontal, side: .after, flavor: .file, panelConfig: ["path": .string(cwd)]) }
            }
            Button(ShellL10n.tr("panel.action.split_right_browser")) {
                Task { _ = await model.splitBlock(id, direction: .horizontal, side: .after, flavor: .browser) }
            }
            Divider()
            Button(ShellL10n.tr("panel.action.split_down_file")) {
                Task { _ = await model.splitBlock(id, direction: .vertical, side: .after, flavor: .file, panelConfig: ["path": .string(cwd)]) }
            }
            Button(ShellL10n.tr("panel.action.split_down_browser")) {
                Task { _ = await model.splitBlock(id, direction: .vertical, side: .after, flavor: .browser) }
            }
        }
    }
}

/// Builds a pane's right-click menu as an `NSMenu`, for the AppKit views
/// (the terminal, the header's empty stretch).
@MainActor
enum PaneMenus {
    static func make(_ commands: [PaneCommand?], blockID id: String, hasSelection: Bool) -> NSMenu? {
        guard let model = WorkspaceActions.shared.model else { return nil }
        let zoomed = model.effectiveZoomedBlock == id
        let floating = model.block(id)?.layerKind == .floating
        let menu = NSMenu(title: "Pane")
        menu.autoenablesItems = false
        for command in commands {
            guard let command else { menu.addItem(.separator()); continue }
            let item = ClosureMenuItem(title: command.title(zoomed: zoomed, floating: floating)) { [weak model] in
                guard let model else { return }
                command.perform(on: id, in: model)
            }
            item.isEnabled = command.isEnabled(for: id, in: model, hasSelection: hasSelection)
            menu.addItem(item)
        }
        return menu
    }
}

/// A menu item that runs a closure.
final class ClosureMenuItem: NSMenuItem {
    private let handler: @MainActor () -> Void

    init(title: String, handler: @escaping @MainActor () -> Void) {
        self.handler = handler
        super.init(title: title, action: #selector(run), keyEquivalent: "")
        target = self
    }

    required init(coder: NSCoder) { fatalError("init(coder:) is not used") }

    @objc private func run() { MainActor.assumeIsolated { handler() } }
}
#endif
