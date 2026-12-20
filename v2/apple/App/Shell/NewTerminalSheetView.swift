#if os(macOS)
import SwiftUI
import KoreDesign
import KoreProtocol

/// Web-style Quick Launch popover (`v2/web/src/components/shell/NewTerminalPopover.tsx`)
/// rendered in native Apple Liquid Glass (`GlassEffectContainer`, `.koreGlassSurface`).
struct NewTerminalPopoverView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme

    var defaultCwd: String? = nil
    var split: String? = nil
    var onDismiss: () -> Void

    @State private var selectedHostID: String = ""
    @State private var cwd: String = "~"
    @State private var selectedPresetID: String = "shell"
    @State private var customName: String = ""
    @State private var customCommand: String = ""
    @State private var quickSwitchQuery: String = ""
    @State private var launching = false

    private var activePreset: KoreAgentPreset {
        KoreAgentPreset.all.first { $0.id == selectedPresetID } ?? KoreAgentPreset.all[0]
    }

    private var recentDirs: [String] {
        model.recentWorkingDirectories(forHostID: selectedHostID.isEmpty ? nil : selectedHostID)
    }

    private var submitLabel: String {
        let trimmedCmd = customCommand.trimmingCharacters(in: .whitespacesAndNewlines)
        if activePreset.driver != "shell" && trimmedCmd.isEmpty {
            return ShellL10n.tr("new_terminal.launch_preset", activePreset.label)
        }
        return split != nil ? ShellL10n.tr("new_terminal.split_button") : ShellL10n.tr("new_terminal.new_button")
    }

    private var matchingTabs: [(tab: KoreTabRef, title: String, subtitle: String, block: KorePaneInfo?)] {
        let q = quickSwitchQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let all = model.tabOrder.map { tab -> (KoreTabRef, String, String, KorePaneInfo?) in
            let win = model.window(tab)
            let title = win.map { SidebarText.tabTitle($0, in: model) } ?? tab.windowID
            let rep = model.representativeBlock(of: tab).flatMap(model.block)
            let cwdStr = PaneTitle.cwd(rep) ?? ""
            let sess = model.sessionLabel(tab.sessionID)
            let sub = [sess, cwdStr].filter { !$0.isEmpty }.joined(separator: " · ")
            return (tab, title, sub, rep)
        }
        guard !q.isEmpty else { return Array(all.prefix(6)) }
        return Array(all.filter { item in
            "\(item.1) \(item.2) \(item.3?.flavor ?? "")".lowercased().contains(q)
        }.prefix(8))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            // Fixed Header
            HStack {
                HStack(spacing: 6) {
                    Image(systemName: "terminal.fill")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Color.accentColor)
                    Text(split != nil ? ShellL10n.tr("new_terminal.title.split") : ShellL10n.tr("new_terminal.title.new"))
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(theme.primaryText)
                }
                Spacer()
                Button(action: onDismiss) {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(theme.secondaryText)
                        .frame(width: 22, height: 22)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
            }

            // Scrollable form body so NSPopover never clips on shorter windows
            ScrollView(.vertical, showsIndicators: false) {
                VStack(alignment: .leading, spacing: 12) {
                    // Target Host selector
                    if !model.hosts.isEmpty {
                        VStack(alignment: .leading, spacing: 5) {
                            HStack(spacing: 4) {
                                Image(systemName: "server.rack")
                                    .font(.system(size: 10))
                                    .foregroundStyle(theme.secondaryText)
                                Text(ShellL10n.tr("new_terminal.target_host"))
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundStyle(theme.secondaryText)
                            }
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 6) {
                            ForEach(KoreHostDirectory.ordered(model.hosts, active: model.activeHostID)) { host in
                                let isSelected = selectedHostID == host.id
                                let isConnected = model.activeHostID == host.id || model.hostPool.state(for: host.id) == .connected
                                Button {
                                    selectedHostID = host.id
                                } label: {
                                    HStack(spacing: 5) {
                                        Circle()
                                            .fill(isConnected ? Color.green : Color.secondary.opacity(0.5))
                                            .frame(width: 6, height: 6)
                                        Text(host.label)
                                            .font(.system(size: 11.5, weight: isSelected ? .semibold : .regular))
                                            .lineLimit(1)
                                    }
                                    .padding(.horizontal, 10)
                                    .frame(height: 26)
                                    .foregroundStyle(isSelected ? Color.accentColor : theme.primaryText)
                                    .background(
                                        Capsule().fill(isSelected ? Color.accentColor.opacity(0.16) : fieldBg)
                                    )
                                    .overlay(
                                        Capsule().strokeBorder(isSelected ? Color.accentColor.opacity(0.45) : theme.divider, lineWidth: 0.5)
                                    )
                                    .contentShape(Capsule())
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                }
            }

            // Agent Presets (calm flat selection tiles inside system glass popover)
            VStack(alignment: .leading, spacing: 6) {
                Text(ShellL10n.tr("new_terminal.presets.header"))
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(theme.secondaryText)

                LazyVGrid(columns: [GridItem(.adaptive(minimum: 94), spacing: 6)], alignment: .leading, spacing: 6) {
                    ForEach(KoreAgentPreset.all) { preset in
                        let isSelected = selectedPresetID == preset.id && customCommand.trimmingCharacters(in: .whitespaces).isEmpty
                        Button {
                            withAnimation(.easeOut(duration: 0.16)) {
                                selectedPresetID = preset.id
                                customCommand = ""
                            }
                        } label: {
                            HStack(spacing: 5) {
                                KoreAgentBrandIcon(
                                    provider: preset.driver,
                                    size: 13,
                                    monochromeColor: nil
                                )
                                Text(preset.label)
                                    .font(.system(size: 12, weight: isSelected ? .semibold : .medium))
                                    .foregroundStyle(isSelected ? Color.accentColor : theme.primaryText)
                                    .lineLimit(1)
                            }
                            .frame(maxWidth: .infinity)
                            .frame(height: 30)
                            .background(
                                RoundedRectangle(cornerRadius: 8, style: .continuous)
                                    .fill(isSelected ? Color.accentColor.opacity(0.16) : fieldBg)
                            )
                            .overlay(
                                RoundedRectangle(cornerRadius: 8, style: .continuous)
                                    .strokeBorder(isSelected ? Color.accentColor.opacity(0.55) : theme.divider, lineWidth: isSelected ? 1.0 : 0.5)
                            )
                            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    }
                }
            }

            // Working Directory + Submit CTA
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    HStack(spacing: 6) {
                        Image(systemName: "folder")
                            .font(.system(size: 11))
                            .foregroundStyle(theme.secondaryText)
                        TextField(ShellL10n.tr("new_terminal.cwd.placeholder"), text: $cwd)
                            .textFieldStyle(.plain)
                            .font(.system(size: 12, design: .monospaced))
                            .onSubmit { Task { await launch() } }
                    }
                    .padding(.horizontal, 9)
                    .frame(height: 32)
                    .background(fieldBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                            .strokeBorder(theme.divider, lineWidth: 0.5)
                    )

                    Button {
                        Task { await launch() }
                    } label: {
                        HStack(spacing: 5) {
                            if launching {
                                ProgressView().controlSize(.mini)
                            } else {
                                KoreAgentBrandIcon(provider: activePreset.driver, size: 12, monochromeColor: .white)
                            }
                            Text(submitLabel)
                                .font(.system(size: 12, weight: .semibold))
                                .lineLimit(1)
                        }
                        .padding(.horizontal, 12)
                        .frame(height: 32)
                    }
                    .koreGlassButton(prominent: true)
                    .disabled(launching || !model.connected)
                }

                // Recent working directories chips
                if !recentDirs.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 5) {
                            ForEach(recentDirs, id: \.self) { dir in
                                let selected = model.normalizeProjectPath(cwd) == dir
                                let shortLabel = dir == "~" ? "~" : ((dir as NSString).lastPathComponent.isEmpty ? dir : (dir as NSString).lastPathComponent)
                                Button {
                                    cwd = dir
                                } label: {
                                    Text(shortLabel)
                                        .font(.system(size: 10.5, weight: selected ? .semibold : .regular, design: .monospaced))
                                        .foregroundStyle(selected ? theme.primaryText : theme.secondaryText)
                                        .padding(.horizontal, 7)
                                        .padding(.vertical, 3)
                                        .background(
                                            (selected ? Color.accentColor.opacity(0.18) : fieldBg),
                                            in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                                        )
                                        .overlay(
                                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                                .strokeBorder(selected ? Color.accentColor.opacity(0.45) : theme.divider, lineWidth: 0.6)
                                        )
                                }
                                .buttonStyle(.plain)
                                .help(dir)
                            }
                        }
                    }
                }
            }

            // Custom Name + Custom Command
            HStack(spacing: 6) {
                TextField(ShellL10n.tr("new_terminal.name.placeholder"), text: $customName)
                    .textFieldStyle(.plain)
                    .font(.system(size: 11.5))
                    .padding(.horizontal, 8)
                    .frame(height: 29)
                    .background(fieldBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(theme.divider, lineWidth: 0.6))
                    .onSubmit { Task { await launch() } }

                TextField(ShellL10n.tr("new_terminal.command.placeholder"), text: $customCommand)
                    .textFieldStyle(.plain)
                    .font(.system(size: 11.5, design: .monospaced))
                    .padding(.horizontal, 8)
                    .frame(height: 29)
                    .background(fieldBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(theme.divider, lineWidth: 0.5))
                    .onSubmit { Task { await launch() } }
            }

            // Quick Polymorphic Panel Launchers (Files Panel & Browser Panel inside unified Tab/Split layout)
            HStack(spacing: 6) {
                Button {
                    let targetPath = cwd.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "~" : cwd
                    shell.openFiles(path: targetPath, in: model, asNewTab: split == nil)
                    onDismiss()
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "folder")
                            .font(.system(size: 11, weight: .medium))
                        Text(ShellL10n.tr("panel.action.new_tab_file"))
                            .font(.system(size: 11.5, weight: .medium))
                            .lineLimit(1)
                    }
                    .foregroundStyle(theme.primaryText)
                    .frame(maxWidth: .infinity)
                    .frame(height: 29)
                    .background(fieldBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(theme.divider, lineWidth: 0.5))
                    .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(!model.connected)

                Button {
                    shell.openBrowser(in: model, asNewTab: split == nil)
                    onDismiss()
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "globe")
                            .font(.system(size: 11, weight: .medium))
                        Text(ShellL10n.tr("panel.action.new_tab_browser"))
                            .font(.system(size: 11.5, weight: .medium))
                            .lineLimit(1)
                    }
                    .foregroundStyle(theme.primaryText)
                    .frame(maxWidth: .infinity)
                    .frame(height: 29)
                    .background(fieldBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(theme.divider, lineWidth: 0.5))
                    .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(!model.connected)
            }

            // Quick switch to existing tabs
            if !model.tabOrder.isEmpty {
                Divider().opacity(0.5)
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        Image(systemName: "magnifyingglass")
                            .font(.system(size: 11))
                            .foregroundStyle(theme.tertiaryText)
                        TextField(ShellL10n.tr("new_terminal.quick_switch.placeholder"), text: $quickSwitchQuery)
                            .textFieldStyle(.plain)
                            .font(.system(size: 11.5))
                    }
                    .padding(.horizontal, 8)
                    .frame(height: 27)
                    .background(fieldBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))

                    ScrollView {
                        LazyVStack(spacing: 2) {
                            ForEach(matchingTabs, id: \.tab) { item in
                                Button {
                                    model.select(tab: item.tab)
                                    shell.mainView = .workspace
                                    onDismiss()
                                } label: {
                                    HStack(spacing: 8) {
                                        KoreAgentBrandIcon(block: item.block, size: 14)
                                            .frame(width: 16)
                                        VStack(alignment: .leading, spacing: 1) {
                                            Text(item.title)
                                                .font(.system(size: 12, weight: .medium))
                                                .foregroundStyle(theme.primaryText)
                                                .lineLimit(1)
                                            if !item.subtitle.isEmpty {
                                                Text(item.subtitle)
                                                    .font(.system(size: 10.5))
                                                    .foregroundStyle(theme.secondaryText)
                                                    .lineLimit(1)
                                            }
                                        }
                                        Spacer()
                                    }
                                    .padding(.horizontal, 7)
                                    .padding(.vertical, 5)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                    .frame(maxHeight: 132)
                }
            }
                }
            }
            .frame(maxHeight: 468)
        }
        .padding(14)
        .frame(width: 392)
        .frame(maxHeight: 520)
        .onAppear {
            selectedHostID = model.activeHostID ?? model.hosts.first?.id ?? ""
            cwd = defaultCwd?.isEmpty == false ? defaultCwd! : "~"
        }
    }

    private var fieldBg: Color {
        scheme == .dark ? Color.white.opacity(0.06) : Color.black.opacity(0.04)
    }

    private func launch() async {
        guard !launching else { return }
        launching = true
        defer { launching = false }
        let trimmedCmd = customCommand.trimmingCharacters(in: .whitespacesAndNewlines)
        let cmdParts: [String]? = {
            if !trimmedCmd.isEmpty {
                return trimmedCmd.split(whereSeparator: \.isWhitespace).map(String.init)
            }
            return activePreset.command
        }()
        let provider: String? = (trimmedCmd.isEmpty && activePreset.driver != "shell") ? activePreset.driver : nil
        let ok = await model.launchTerminal(
            hostID: selectedHostID.isEmpty ? nil : selectedHostID,
            cwd: cwd,
            label: customName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : customName,
            command: cmdParts,
            provider: provider,
            split: split
        )
        if ok {
            shell.mainView = .workspace
            onDismiss()
        }
    }
}
#endif
