#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreWorkbench

/// iPadOS Liquid Glass Command Palette (`⇧⌘P`) matching macOS palette ergonomics.
struct IPadCommandPaletteOverlay: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @ObservedObject private var actions = IOSWorkspaceActions.shared

    @State private var query = ""
    @FocusState private var searchFocused: Bool

    private struct CommandEntry: Identifiable {
        let id: String
        let title: String
        let category: String
        let shortcut: String?
    }

    private var entries: [CommandEntry] {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        var all = actions.catalog.actions.compactMap { info -> CommandEntry? in
            guard let title = info.title, !info.name.hasPrefix("client.setting."),
                  info.args?.required.isEmpty ?? true else { return nil }
            guard actions.canPerform(KoreActionInvocation(action: info.name), in: shell.windowScene) else {
                return nil
            }
            let category = info.category ?? "General"
            let shortcut = actions.shortcutLabel(info.name)
            if !q.isEmpty {
                let hay = "\(title) \(info.name) \(category) \(info.keywords ?? "")".lowercased()
                guard hay.contains(q) else { return nil }
            }
            return CommandEntry(id: info.name, title: title, category: category, shortcut: shortcut)
        }
        let workbenchExtras: [(id: String, title: String, keywords: String)] = [
            ("kore.overview.toggle", ShellL10n.tr("palette.overview"), "overview dashboard hosts telemetry 总览"),
            ("kore.files.open", ShellL10n.tr("palette.files"), "files explorer remote directory 远端 文件 浏览"),
            ("kore.browser.open", ShellL10n.tr("palette.browser"), "browser web preview port localhost 浏览器 预览"),
            ("kore.hosts.center", ShellL10n.tr("palette.hosts"), "hosts pairing qr tunnel notifications 主机 配对 转发 通知"),
            ("kore.session.share", ShellL10n.tr("palette.share"), "share link session readonly 分享 会话"),
        ]
        for extra in workbenchExtras {
            if extra.id != "kore.hosts.center" && !model.connected { continue }
            if !q.isEmpty {
                let hay = "\(extra.title) \(extra.id) \(extra.keywords)".lowercased()
                guard hay.contains(q) else { continue }
            }
            all.append(CommandEntry(id: extra.id, title: extra.title, category: "Kore Workbench", shortcut: nil))
        }
        return all.sorted { a, b in
            if a.category != b.category { return a.category < b.category }
            return a.title < b.title
        }
    }

    var body: some View {
        ZStack {
            Color.black.opacity(0.28)
                .ignoresSafeArea()
                .onTapGesture { dismiss() }

            VStack(spacing: 0) {
                HStack(spacing: 10) {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 16, weight: .medium))
                        .foregroundStyle(.secondary)
                    TextField("Type a command…", text: $query)
                        .font(.system(size: 16))
                        .focused($searchFocused)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .onSubmit {
                            if let first = entries.first {
                                run(first.id)
                            }
                        }
                    if !query.isEmpty {
                        Button { query = "" } label: {
                            Image(systemName: "xmark.circle.fill")
                                .foregroundStyle(.secondary)
                        }
                    }
                    Button("Esc") { dismiss() }
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 3)
                        .background(Color.primary.opacity(0.08), in: RoundedRectangle(cornerRadius: 6))
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)

                Divider()

                if entries.isEmpty {
                    Text("No matching commands")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, minHeight: 120)
                } else {
                    ScrollView {
                        LazyVStack(spacing: 2) {
                            ForEach(entries) { entry in
                                Button {
                                    run(entry.id)
                                } label: {
                                    HStack(spacing: 10) {
                                        VStack(alignment: .leading, spacing: 1) {
                                            Text(entry.title)
                                                .font(.system(size: 15, weight: .medium))
                                                .foregroundStyle(.primary)
                                            Text(entry.category)
                                                .font(.caption)
                                                .foregroundStyle(.secondary)
                                        }
                                        Spacer()
                                        if let shortcut = entry.shortcut {
                                            Text(shortcut)
                                                .font(.caption.monospaced())
                                                .foregroundStyle(.secondary)
                                                .padding(.horizontal, 6)
                                                .padding(.vertical, 2)
                                                .background(Color.primary.opacity(0.08), in: RoundedRectangle(cornerRadius: 5))
                                        }
                                    }
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 9)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(.vertical, 6)
                    }
                    .frame(maxHeight: 340)
                }
            }
            .frame(maxWidth: 520)
            .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
            .shadow(color: .black.opacity(0.28), radius: 28, y: 12)
            .padding(.horizontal, 24)
            .padding(.top, 64)
            .frame(maxHeight: .infinity, alignment: .top)
        }
        .onAppear { searchFocused = true }
    }

    private func run(_ actionID: String) {
        dismiss()
        switch actionID {
        case "kore.overview.toggle":
            shell.mainView = shell.mainView == .overview ? .workspace : .overview
        case "kore.files.open":
            let cwd = (shell.activeBlockID ?? model.selectedBlock).flatMap { IOSBlockPresentation.abbreviatedCwd(model.block($0)) }
            shell.openFiles(path: cwd, in: model)
        case "kore.browser.open":
            shell.openBrowser(in: model)
        case "kore.hosts.center":
            shell.openHostsCenter()
        case "kore.session.share":
            let sid = model.selectedSession ?? model.sessions.first
            let bid = shell.activeBlockID ?? model.selectedBlock
            let title = bid.flatMap { IOSBlockPresentation.displayTitle(model.block($0), fallback: "") }
            shell.openShare(sessionID: sid, blockID: bid, title: title?.isEmpty == false ? title : nil)
        default:
            actions.perform(actionID, nil, in: shell.windowScene)
        }
    }

    private func dismiss() {
        withAnimation(.spring(response: 0.22, dampingFraction: 0.9)) {
            shell.showCommandPalette = false
        }
        IOSTerminalFocusCoordinator.shared.restoreFocusToActivePane(in: shell.window)
    }
}

/// iPadOS Liquid Glass Quick Session & Tab Switcher (`⌘K`).
struct IPadQuickSessionSwitcherOverlay: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    let onSelectBlock: (String) -> Void

    @State private var query = ""
    @FocusState private var searchFocused: Bool

    private struct SwitcherItem: Identifiable {
        let id: String
        let sessionID: String
        let sessionTitle: String
        let tabTitle: String
        let subtitle: String?
        let blockID: String
        let isCurrent: Bool
    }

    private var items: [SwitcherItem] {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        var out: [SwitcherItem] = []
        for sessionID in model.sessions {
            let sTitle = model.sessionLabel(sessionID)
            for tab in model.tabs(in: sessionID) {
                guard let blockID = model.representativeBlock(of: tab) else { continue }
                let block = model.block(blockID)
                let tabTitle = IOSBlockPresentation.displayTitle(block, fallback: tab.windowID)
                let cwd = IOSBlockPresentation.abbreviatedCwd(block)
                if !q.isEmpty {
                    let hay = "\(sTitle) \(tabTitle) \(cwd ?? "") \(blockID)".lowercased()
                    guard hay.contains(q) else { continue }
                }
                out.append(SwitcherItem(
                    id: "\(sessionID):\(tab.windowID)",
                    sessionID: sessionID,
                    sessionTitle: sTitle,
                    tabTitle: tabTitle,
                    subtitle: cwd,
                    blockID: blockID,
                    isCurrent: shell.activeBlockID == blockID
                ))
            }
        }
        return out
    }

    var body: some View {
        ZStack {
            Color.black.opacity(0.28)
                .ignoresSafeArea()
                .onTapGesture { dismiss() }

            VStack(spacing: 0) {
                HStack(spacing: 10) {
                    Image(systemName: "rectangle.stack")
                        .font(.system(size: 16, weight: .medium))
                        .foregroundStyle(.secondary)
                    TextField("Switch session or tab…", text: $query)
                        .font(.system(size: 16))
                        .focused($searchFocused)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .onSubmit {
                            if let first = items.first {
                                jump(to: first)
                            }
                        }
                    if !query.isEmpty {
                        Button { query = "" } label: {
                            Image(systemName: "xmark.circle.fill")
                                .foregroundStyle(.secondary)
                        }
                    }
                    Button("Esc") { dismiss() }
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 3)
                        .background(Color.primary.opacity(0.08), in: RoundedRectangle(cornerRadius: 6))
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)

                Divider()

                if items.isEmpty {
                    Text("No matching sessions or tabs")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, minHeight: 110)
                } else {
                    ScrollView {
                        LazyVStack(spacing: 2) {
                            ForEach(items) { item in
                                Button {
                                    jump(to: item)
                                } label: {
                                    HStack(spacing: 10) {
                                        Image(systemName: item.isCurrent ? "checkmark.circle.fill" : "terminal")
                                            .font(.system(size: 14))
                                            .foregroundStyle(item.isCurrent ? Color.accentColor : .secondary)
                                        VStack(alignment: .leading, spacing: 1) {
                                            Text(item.tabTitle)
                                                .font(.system(size: 15, weight: .medium))
                                                .foregroundStyle(.primary)
                                            HStack(spacing: 6) {
                                                Text(item.sessionTitle)
                                                if let sub = item.subtitle {
                                                    Text("·")
                                                    Text(sub)
                                                }
                                            }
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                            .lineLimit(1)
                                        }
                                        Spacer()
                                    }
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 9)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(.vertical, 6)
                    }
                    .frame(maxHeight: 340)
                }
            }
            .frame(maxWidth: 480)
            .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
            .shadow(color: .black.opacity(0.28), radius: 28, y: 12)
            .padding(.horizontal, 24)
            .padding(.top, 64)
            .frame(maxHeight: .infinity, alignment: .top)
        }
        .onAppear { searchFocused = true }
    }

    private func jump(to item: SwitcherItem) {
        dismiss()
        onSelectBlock(item.blockID)
    }

    private func dismiss() {
        withAnimation(.spring(response: 0.22, dampingFraction: 0.9)) {
            shell.showSessionSwitcher = false
        }
        IOSTerminalFocusCoordinator.shared.restoreFocusToActivePane(in: shell.window)
    }
}

/// Liquid Glass dock tray shown at bottom-right of iPad workspace when floating panes are minimized.
struct IPadMinimizedFloatingDock: View {
    @EnvironmentObject private var model: WorkspaceModel
    let sessionID: String
    let layers: [KoreLayerView]
    let onRestore: (KoreLayerView) -> Void

    var body: some View {
        KoreGlassContainer(spacing: 8) {
            HStack(spacing: 8) {
                ForEach(layers, id: \.layerID) { layer in
                    let blockID = layer.blocks.first?.blockID
                    let title = blockID.flatMap(model.block).map {
                        IOSBlockPresentation.displayTitle($0, fallback: "Floating")
                    } ?? "Floating"
                    Button {
                        onRestore(layer)
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "macwindow.on.rectangle")
                                .font(.system(size: 12, weight: .medium))
                            Text(title)
                                .font(.system(size: 13, weight: .medium))
                                .lineLimit(1)
                        }
                        .foregroundStyle(.white)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 7)
                    }
                    .buttonStyle(.plain)
                    .koreGlassSurface(.interactive(), in: .capsule)
                }
            }
        }
        .environment(\.colorScheme, .dark)
        .padding(14)
    }
}
#endif
