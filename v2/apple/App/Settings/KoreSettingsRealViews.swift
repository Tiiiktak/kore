#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreWorkbench

// MARK: - Remote Hosts (wired to WorkspaceModel & KoreHostStore)

struct RemoteHostsSettingsSection: View {
    @ObservedObject private var actions = WorkspaceActions.shared
    @State private var hosts: [KoreHostProfile] = []
    @State private var defaultHostID: String?
    @State private var showAddSheet = false
    @State private var editingDraft: KoreHostDraft?
    @State private var removingHost: KoreHostProfile?

    private var model: WorkspaceModel? { actions.model }

    var body: some View {
        Section {
            if displayedHosts.isEmpty {
                HStack(spacing: 10) {
                    Image(systemName: "server.rack")
                        .font(.title3)
                        .foregroundStyle(.secondary)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("No Saved Remote Hosts")
                            .font(.subheadline.weight(.medium))
                        Text("Add an HTTPS, SSH, Relay, or pairing link to connect to a remote Kore daemon.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                }
                .padding(.vertical, 6)
            } else {
                ForEach(displayedHosts) { profile in
                    hostRow(profile)
                }
            }

            HStack {
                Button {
                    if let shell = actions.shell {
                        shell.addHost()
                    } else {
                        editingDraft = KoreHostDraft()
                    }
                } label: {
                    Label("Add / Pair Remote Host…", systemImage: "plus")
                }
                .koreGlassButton(prominent: true)
                Spacer()
                if let model, model.connected {
                    Button("Disconnect Active") {
                        model.disconnect()
                    }
                    .controlSize(.small)
                }
            }
            .padding(.top, 4)
        } header: {
            Text("Saved Remote Hosts")
        } footer: {
            Text("Credentials are stored securely in your macOS Keychain. The default host reconnects automatically at launch.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .onAppear { reloadHosts() }
        .onReceive(NotificationCenter.default.publisher(for: UserDefaults.didChangeNotification)) { _ in
            reloadHosts()
        }
        .sheet(item: Binding(
            get: { editingDraft.map { HostSheetRequest(draft: $0) } },
            set: { if $0 == nil { editingDraft = nil; reloadHosts() } }
        )) { req in
            if let model {
                HostEditorSheet(draft: req.draft)
                    .environmentObject(model)
                    .environmentObject(actions.shell ?? ShellState())
            }
        }
        .alert("Remove “\(removingHost?.label ?? "Host")”?", isPresented: Binding(
            get: { removingHost != nil },
            set: { if !$0 { removingHost = nil } }
        )) {
            Button("Cancel", role: .cancel) {}
            Button("Remove Host", role: .destructive) {
                if let target = removingHost {
                    if let model {
                        model.removeHost(target.id)
                    } else {
                        try? WorkspaceModel.makeHostStore().remove(id: target.id)
                    }
                    reloadHosts()
                }
            }
        } message: {
            Text("Sessions running on the remote server stay alive; only the saved profile and Keychain token are removed from this Mac.")
        }
    }

    private var displayedHosts: [KoreHostProfile] {
        model?.hosts ?? hosts
    }

    private func reloadHosts() {
        let store = model?.hostStore ?? WorkspaceModel.makeHostStore()
        hosts = store.list()
        defaultHostID = KoreHostDirectory.launchHost(displayedHosts)?.id
    }

    @ViewBuilder
    private func hostRow(_ profile: KoreHostProfile) -> some View {
        let isActive = model?.connected == true && model?.activeHostID == profile.id
        let isConnecting = model?.connectingHostID == profile.id
        let isDefault = profile.id == defaultHostID
        let err = model?.hostErrors[profile.id]

        HStack(spacing: 10) {
            Circle()
                .fill(isActive ? Color.green : (isConnecting ? Color.orange : (err != nil ? Color.red : Color.secondary.opacity(0.45))))
                .frame(width: 8, height: 8)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(profile.label)
                        .font(.body.weight(.medium))
                    if isActive {
                        badge("Connected", color: .green)
                    } else if isConnecting {
                        badge("Connecting…", color: .orange)
                    }
                    if isDefault {
                        badge("Default", color: .accentColor)
                    }
                }
                Text(profile.primaryEndpoint ?? "")
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                if let err {
                    Text(err)
                        .font(.caption2)
                        .foregroundStyle(.red)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 8)
            if isActive {
                Button("Disconnect") { model?.disconnect() }
                    .controlSize(.small)
            } else {
                Button("Connect") {
                    guard let model else { return }
                    Task { await model.connect(toHost: profile.id) }
                }
                .controlSize(.small)
                .disabled(model == nil || isConnecting)
            }
            if !isDefault {
                Button("Set Default") {
                    setDefault(profile)
                }
                .controlSize(.small)
            }
            Button("Edit") {
                if let model, let shell = actions.shell {
                    shell.editHost(profile.id, in: model)
                } else if let model {
                    editingDraft = KoreHostDraft(editing: profile, hasSavedToken: model.hasSavedToken(profile.id))
                }
            }
            .controlSize(.small)
            Button(role: .destructive) {
                removingHost = profile
            } label: {
                Image(systemName: "trash")
            }
            .buttonStyle(.borderless)
            .help("Remove Host")
        }
        .padding(.vertical, 3)
    }

    private func setDefault(_ profile: KoreHostProfile) {
        let store = model?.hostStore ?? WorkspaceModel.makeHostStore()
        try? store.setDefault(id: profile.id)
        if let model {
            model.hosts = store.list()
        }
        reloadHosts()
    }

    private func badge(_ text: String, color: Color) -> some View {
        Text(text)
            .font(.caption2.weight(.semibold))
            .padding(.horizontal, 6)
            .padding(.vertical, 1)
            .background(color.opacity(0.16), in: Capsule())
            .foregroundStyle(color)
    }
}

// MARK: - Shortcuts / Keybindings (wired to KoreKeymap + live key recorder)

struct ShortcutsSettingsSection: View {
    @ObservedObject private var actions = WorkspaceActions.shared
    @Binding var spotlightActionID: String?
    @State private var filter = ""
    @State private var recordingActionID: String?
    @State private var recorderMonitor: Any?
    @State private var lastRecorderError: String?

    private struct ShortcutRowItem: Identifiable {
        let id: String
        let title: String
        let category: String
        let shortcutLabel: String?
        let isCustom: Bool
    }

    private var items: [ShortcutRowItem] {
        let q = filter.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let list = actions.catalog.actions.compactMap { info -> ShortcutRowItem? in
            guard let title = info.title, !info.name.hasPrefix("client.setting."),
                  info.args?.required.isEmpty ?? true else { return nil }
            let label = actions.shortcutLabel(info.name)
            let isCustom = actions.userOverrides[info.name] != nil
            let category = info.category ?? "General"
            if !q.isEmpty {
                let hay = "\(title) \(info.name) \(category) \(info.keywords) \(label ?? "")".lowercased()
                guard hay.contains(q) else { return nil }
            }
            return ShortcutRowItem(
                id: info.name,
                title: title,
                category: category,
                shortcutLabel: label,
                isCustom: isCustom
            )
        }
        return list.sorted { a, b in
            if a.category != b.category { return a.category < b.category }
            return a.title < b.title
        }
    }

    var body: some View {
        Section {
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("Filter shortcuts by command or key…", text: $filter)
                    .textFieldStyle(.plain)
                if !filter.isEmpty {
                    Button { filter = "" } label: {
                        Image(systemName: "xmark.circle.fill").foregroundStyle(.secondary)
                    }
                    .buttonStyle(.borderless)
                }
                Spacer()
                Button("Copy as Lua") {
                    copyLuaExport()
                }
                .controlSize(.small)
                if !actions.userOverrides.isEmpty {
                    Button("Reset All") {
                        stopRecording()
                        actions.resetAllUserShortcuts()
                    }
                    .controlSize(.small)
                }
            }

            if let error = lastRecorderError {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }

            if !actions.diagnostics.isEmpty {
                ForEach(Array(actions.diagnostics.prefix(3).enumerated()), id: \.offset) { _, diag in
                    Label(diag.message, systemImage: "exclamationmark.circle")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
            }

            ForEach(items) { item in
                shortcutRow(item)
                    .id("shortcut.\(item.id)")
            }
        } header: {
            Text("Keyboard Shortcuts (\(items.count))")
        } footer: {
            Text("Click any shortcut pill to record a new key combination. Press Escape to cancel recording.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .onAppear {
            if let target = spotlightActionID {
                filter = ""
                beginRecording(for: target)
                spotlightActionID = nil
            }
        }
        .onChange(of: spotlightActionID) { _, target in
            guard let target else { return }
            filter = ""
            beginRecording(for: target)
            spotlightActionID = nil
        }
        .onDisappear { stopRecording() }
    }

    @ViewBuilder
    private func shortcutRow(_ item: ShortcutRowItem) -> some View {
        let isRecording = recordingActionID == item.id
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(item.title)
                        .font(.body)
                    if item.isCustom {
                        Text("Custom")
                            .font(.caption2.weight(.semibold))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(Color.accentColor.opacity(0.16), in: Capsule())
                            .foregroundStyle(Color.accentColor)
                    }
                }
                Text("\(item.category) · \(item.id)")
                    .font(.caption2.monospaced())
                    .foregroundStyle(.secondary)
            }
            Spacer(minLength: 8)
            Button {
                if isRecording {
                    stopRecording()
                } else {
                    beginRecording(for: item.id)
                }
            } label: {
                Text(isRecording ? "Press Shortcut…" : (item.shortcutLabel ?? "Record…"))
                    .font(.system(size: 12, weight: .medium, design: .monospaced))
                    .padding(.horizontal, 10)
                    .padding(.vertical, 4)
                    .background(
                        RoundedRectangle(cornerRadius: 6, style: .continuous)
                            .fill(isRecording ? Color.accentColor.opacity(0.24) : Color.primary.opacity(0.08))
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 6, style: .continuous)
                            .strokeBorder(isRecording ? Color.accentColor : Color.primary.opacity(0.14), lineWidth: 1)
                    )
            }
            .buttonStyle(.plain)
            if item.isCustom {
                Button {
                    if isRecording { stopRecording() }
                    actions.resetUserShortcut(forAction: item.id)
                } label: {
                    Image(systemName: "arrow.uturn.backward")
                }
                .buttonStyle(.borderless)
                .help("Restore Default Shortcut")
            }
        }
        .padding(.vertical, 2)
    }

    private func beginRecording(for actionID: String) {
        stopRecording()
        lastRecorderError = nil
        recordingActionID = actionID
        recorderMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            MainActor.assumeIsolated {
                guard let current = recordingActionID else { return }
                if event.keyCode == 53 && event.modifierFlags.intersection(.deviceIndependentFlagsMask).isEmpty {
                    // Escape cancels recording
                    stopRecording()
                    return
                }
                guard let press = KoreMacKeyChord.press(for: event) else { return }
                if KoreKeymap.neverBindKeys.contains(press.chord) {
                    lastRecorderError = "\(KoreMacKeyChord.glyphs(press.chord)) is reserved by macOS."
                    stopRecording()
                    return
                }
                actions.setUserShortcut(press.chord.description, forAction: current)
                stopRecording()
            }
            return nil
        }
    }

    private func stopRecording() {
        if let monitor = recorderMonitor {
            NSEvent.removeMonitor(monitor)
            recorderMonitor = nil
        }
        recordingActionID = nil
    }

    private func copyLuaExport() {
        var lines = ["-- Kore user keymap overrides"]
        for (action, keys) in actions.userOverrides.sorted(by: { $0.key < $1.key }) {
            lines.append("rex.bind(\"\(keys)\", \"\(action)\")")
        }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(lines.joined(separator: "\n"), forType: .string)
    }
}

// MARK: - Advanced Appearance (wired live to WindowBackdrop & PaneFill)

struct AdvancedAppearanceSettingsSection: View {
    @ObservedObject private var advanced = KoreAdvancedAppearanceStore.shared

    var body: some View {
        Section {
            sliderRow(
                title: "Window Transparency",
                detail: "\(Int((advanced.windowTransparency * 100).rounded()))%",
                value: $advanced.windowTransparency,
                range: 0...0.85
            )
            sliderRow(
                title: "Background Blur",
                detail: "\(Int((advanced.backgroundBlur * 100).rounded()))%",
                value: $advanced.backgroundBlur,
                range: 0...1.0
            )
            sliderRow(
                title: "Glass Corner Radius",
                detail: "\(Int(advanced.glassCornerRadius.rounded())) pt",
                value: $advanced.glassCornerRadius,
                range: 6...24
            )
            sliderRow(
                title: "Theme Tint Strength",
                detail: "\(Int((advanced.tintStrength * 100).rounded()))%",
                value: $advanced.tintStrength,
                range: 0...1.0
            )
            HStack {
                Spacer()
                Button("Reset Material Sliders") {
                    advanced.reset()
                }
                .controlSize(.small)
            }
        } header: {
            Text("Advanced Appearance")
        } footer: {
            Text("Adjustments apply live to Liquid Glass window backdrops and pane cards.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }

    private func sliderRow(title: String, detail: String, value: Binding<Double>, range: ClosedRange<Double>) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(title)
                Spacer()
                Text(detail)
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
            Slider(value: value, in: range)
        }
        .padding(.vertical, 2)
    }
}

// MARK: - Terminal Themes Gallery (wired live to PaneTheme & Metal)

struct ThemesGallerySettingsSection: View {
    @ObservedObject private var themes = KoreThemeSelectionStore.shared
    @State private var editingMode: Int = 0 // 0 = Dark, 1 = Light

    private var selectedID: String {
        editingMode == 0 ? themes.darkThemeID : themes.lightThemeID
    }

    var body: some View {
        Section {
            Picker("Appearance Mode", selection: $editingMode) {
                Text("Dark Theme").tag(0)
                Text("Light Theme").tag(1)
            }
            .pickerStyle(.segmented)
            .padding(.bottom, 6)

            LazyVGrid(columns: [GridItem(.adaptive(minimum: 150), spacing: 10)], spacing: 10) {
                ForEach(KoreTerminalThemePreset.all) { preset in
                    themeCard(preset, isSelected: preset.id == selectedID)
                }
            }
            .padding(.vertical, 4)
        } header: {
            Text("Theme Gallery")
        } footer: {
            Text("Selecting a theme immediately updates terminal cards, cursor accents, and ANSI palettes.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }

    private func themeCard(_ preset: KoreTerminalThemePreset, isSelected: Bool) -> some View {
        let bg = PaneTheme.color(preset.vtTheme.background)
        let fg = PaneTheme.color(preset.vtTheme.foreground)
        let swatches = Array(preset.vtTheme.palette.prefix(8))
        return Button {
            if editingMode == 0 {
                themes.darkThemeID = preset.id
            } else {
                themes.lightThemeID = preset.id
            }
        } label: {
            VStack(alignment: .leading, spacing: 6) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("$ kore status")
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(fg)
                    HStack(spacing: 4) {
                        Text("ok")
                            .font(.system(size: 10, weight: .semibold, design: .monospaced))
                            .foregroundStyle(PaneTheme.color(preset.vtTheme.palette.count > 2 ? preset.vtTheme.palette[2] : preset.vtTheme.foreground))
                        Text("~/dev/kore")
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(PaneTheme.color(preset.vtTheme.palette.count > 4 ? preset.vtTheme.palette[4] : preset.vtTheme.foreground))
                    }
                    HStack(spacing: 3) {
                        ForEach(Array(swatches.enumerated()), id: \.offset) { _, color in
                            Circle()
                                .fill(PaneTheme.color(color))
                                .frame(width: 7, height: 7)
                        }
                    }
                    .padding(.top, 2)
                }
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(bg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .strokeBorder(isSelected ? Color.accentColor : Color.primary.opacity(0.14), lineWidth: isSelected ? 2 : 1)
                )

                HStack {
                    Text(preset.name)
                        .font(.caption.weight(isSelected ? .semibold : .regular))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    Spacer()
                    if isSelected {
                        Image(systemName: "checkmark.circle.fill")
                            .font(.caption)
                            .foregroundStyle(Color.accentColor)
                    }
                }
            }
        }
        .buttonStyle(.plain)
    }
}
#endif
