#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreWorkbench

// MARK: - Shortcuts / Keybindings (100% Bilingual, Live Key Recorder & Hover Craft)

struct ShortcutsSettingsSection: View {
    @ObservedObject private var actions = WorkspaceActions.shared
    @ObservedObject private var lang = SettingsLanguageStore.shared
    @Binding var spotlightActionID: String?

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @State private var filter = ""
    @State private var recordingActionID: String?
    @State private var recorderMonitor: Any?
    @State private var lastRecorderError: String?
    @State private var copiedLua = false
    @State private var hoveredActionID: String?

    private struct ShortcutRowItem: Identifiable {
        let id: String
        let title: String
        let category: String
        let shortcutLabel: String?
        let isCustom: Bool
    }

    private var items: [ShortcutRowItem] {
        let q = filter.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let fallbackCategory = SettingsL10n.tr("settings.shortcuts.category.general")
        let list = actions.catalog.actions.compactMap { info -> ShortcutRowItem? in
            guard let title = info.title, !info.name.hasPrefix("client.setting."),
                  info.args?.required.isEmpty ?? true else { return nil }
            let label = actions.shortcutLabel(info.name)
            let isCustom = actions.userOverrides[info.name] != nil
            let category = info.category ?? fallbackCategory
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
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(SettingsL10n.tr("settings.shortcuts.header", items.count))
                        .font(.system(size: 13.5, weight: .semibold))
                        .contentTransition(reduceMotion ? .identity : .numericText(value: Double(items.count)))
                        .animation(reduceMotion ? nil : .snappy(duration: 0.2), value: items.count)
                    Spacer()
                }
                .padding(.horizontal, 4)

                SettingsGroupedCard {
                    HStack(spacing: 8) {
                        HStack(spacing: 6) {
                            Image(systemName: "magnifyingglass")
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                            TextField(SettingsL10n.tr("settings.shortcuts.filter_placeholder"), text: $filter)
                                .textFieldStyle(.plain)
                                .font(.system(size: 12.5))
                            if !filter.isEmpty {
                                Button { filter = "" } label: {
                                    Image(systemName: "xmark.circle.fill")
                                        .font(.system(size: 12))
                                        .foregroundStyle(.secondary)
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(.horizontal, 9)
                        .padding(.vertical, 5)
                        .background(
                            Capsule().fill(colorScheme == .dark ? Color.white.opacity(0.07) : Color.black.opacity(0.05))
                        )

                        Button(copiedLua ? SettingsL10n.tr("settings.shortcuts.copied_lua") : SettingsL10n.tr("settings.shortcuts.copy_lua")) {
                            copyLuaExport()
                        }
                        .controlSize(.small)

                        if !actions.userOverrides.isEmpty {
                            Button(SettingsL10n.tr("settings.shortcuts.reset_all")) {
                                stopRecording()
                                actions.resetAllUserShortcuts()
                            }
                            .controlSize(.small)
                        }
                    }

                    if let error = lastRecorderError {
                        SettingsCardDivider(verticalPadding: 8)
                        Label(error, systemImage: "exclamationmark.triangle.fill")
                            .font(.caption)
                            .foregroundStyle(.orange)
                    }

                    if !actions.diagnostics.isEmpty {
                        SettingsCardDivider(verticalPadding: 8)
                        ForEach(Array(actions.diagnostics.prefix(3).enumerated()), id: \.offset) { _, diag in
                            Label(diag.message, systemImage: "exclamationmark.circle")
                                .font(.caption)
                                .foregroundStyle(.orange)
                        }
                    }

                    SettingsCardDivider(verticalPadding: 10)

                    ForEach(Array(items.enumerated()), id: \.element.id) { idx, item in
                        if idx > 0 {
                            SettingsCardDivider(verticalPadding: 7)
                        }
                        shortcutRow(item)
                            .id("shortcut.\(item.id)")
                    }
                }

                Text(SettingsL10n.tr("settings.shortcuts.footer"))
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 4)
            }
            .settingsStaggeredCard(index: 0)
        }
        .id("shortcuts-lang-\(lang.resolvedLanguageCode)")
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
        let isHovered = hoveredActionID == item.id
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(item.title)
                        .font(.system(size: 13))
                    if item.isCustom {
                        Text(SettingsL10n.tr("settings.shortcuts.custom_badge"))
                            .font(.caption2.weight(.semibold))
                            .padding(.horizontal, 6)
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
                Text(isRecording
                     ? SettingsL10n.tr("settings.shortcuts.press_shortcut")
                     : (item.shortcutLabel ?? SettingsL10n.tr("settings.shortcuts.record")))
                    .font(.system(size: 12, weight: .medium, design: .monospaced))
                    .foregroundStyle(isRecording ? Color.accentColor : .primary)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 4)
                    .background(
                        RoundedRectangle(cornerRadius: 6, style: .continuous)
                            .fill(
                                isRecording
                                    ? Color.accentColor.opacity(0.20)
                                    : (isHovered ? Color.primary.opacity(0.12) : Color.primary.opacity(0.07))
                            )
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 6, style: .continuous)
                            .strokeBorder(isRecording ? Color.accentColor : Color.primary.opacity(0.13), lineWidth: 1)
                    )
            }
            .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.96))
            .onHover { hovering in
                hoveredActionID = hovering ? item.id : (hoveredActionID == item.id ? nil : hoveredActionID)
            }

            if item.isCustom {
                Button {
                    if isRecording { stopRecording() }
                    actions.resetUserShortcut(forAction: item.id)
                } label: {
                    Image(systemName: "arrow.uturn.backward")
                        .font(.caption)
                }
                .buttonStyle(.borderless)
                .help(SettingsL10n.tr("settings.shortcuts.restore_help"))
            }
        }
    }

    private func beginRecording(for actionID: String) {
        stopRecording()
        lastRecorderError = nil
        recordingActionID = actionID
        recorderMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            MainActor.assumeIsolated {
                guard let current = recordingActionID else { return }
                if event.keyCode == 53 && event.modifierFlags.intersection(.deviceIndependentFlagsMask).isEmpty {
                    stopRecording()
                    return
                }
                guard let press = KoreMacKeyChord.press(for: event) else { return }
                if KoreKeymap.neverBindKeys.contains(press.chord) {
                    lastRecorderError = SettingsL10n.tr("settings.shortcuts.reserved_error", KoreMacKeyChord.glyphs(press.chord))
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
        copiedLua = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { copiedLua = false }
    }
}

// MARK: - Terminal Themes Gallery (100% Bilingual, Sliding Mode Switcher & Hover Lift)

struct ThemesGallerySettingsSection: View {
    @ObservedObject var store: KoreSettingsStore
    @ObservedObject private var themes = KoreThemeSelectionStore.shared
    @ObservedObject private var lang = SettingsLanguageStore.shared
    let highlightQuery: String
    let spotlightID: String?

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var editingMode: Int = 0 // 0 = Dark, 1 = Light
    @State private var hoveredThemeID: String?

    private var selectedID: String {
        editingMode == 0 ? themes.darkThemeID : themes.lightThemeID
    }

    private var themeGroups: [KoreSettingGroupSection] {
        KoreSettingsSchema.groups(in: .themes)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 8) {
                SettingsSectionHeader(
                    title: SettingsL10n.tr("settings.themes.gallery.section"),
                    subtitle: SettingsL10n.tr("settings.themes.gallery.footer")
                )
                SettingsGroupedCard(padding: 16) {
                    HStack {
                        SettingsSlidingSegmentedPicker(
                            options: [
                                SettingsSegmentOption(value: 0, title: SettingsL10n.tr("settings.themes.gallery.mode_dark"), systemImage: "moon.fill"),
                                SettingsSegmentOption(value: 1, title: SettingsL10n.tr("settings.themes.gallery.mode_light"), systemImage: "sun.max.fill"),
                            ],
                            selection: $editingMode,
                            namespaceID: "theme-mode-seg"
                        )
                        Spacer()
                    }
                    .padding(.bottom, 14)

                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 148), spacing: 12)], spacing: 12) {
                        ForEach(KoreTerminalThemePreset.all) { preset in
                            themeCard(preset, isSelected: preset.id == selectedID)
                        }
                    }
                }
            }
            .settingsStaggeredCard(index: 0)

            ForEach(Array(themeGroups.enumerated()), id: \.element.id) { idx, group in
                VStack(alignment: .leading, spacing: 8) {
                    SettingsSectionHeader(title: SettingsL10n.groupTitle(tab: .themes, group: group.group))
                    SettingsGroupedCard {
                        ForEach(Array(group.settings.enumerated()), id: \.element.id) { rowIdx, descriptor in
                            if rowIdx > 0 {
                                SettingsCardDivider()
                            }
                            KoreSettingRowView(
                                descriptor: descriptor,
                                store: store,
                                highlightQuery: highlightQuery,
                                isSpotlighted: spotlightID == descriptor.key
                            )
                            .id(descriptor.key)
                        }
                    }
                }
                .settingsStaggeredCard(index: idx + 1)
            }
        }
        .id("themes-lang-\(lang.resolvedLanguageCode)")
    }

    private func themeCard(_ preset: KoreTerminalThemePreset, isSelected: Bool) -> some View {
        let bg = PaneTheme.color(preset.vtTheme.background)
        let fg = PaneTheme.color(preset.vtTheme.foreground)
        let swatches = Array(preset.vtTheme.palette.prefix(8))
        let isHovered = hoveredThemeID == preset.id

        return Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.22)) {
                if editingMode == 0 {
                    themes.darkThemeID = preset.id
                    store.setString(preset.name, forKey: "themes.dark.palette")
                } else {
                    themes.lightThemeID = preset.id
                    store.setString(preset.name, forKey: "themes.light.palette")
                }
            }
        } label: {
            VStack(alignment: .leading, spacing: 6) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("$ kore status")
                        .font(.system(size: 10.5, design: .monospaced))
                        .foregroundStyle(fg)
                    HStack(spacing: 4) {
                        Text("ok")
                            .font(.system(size: 10.5, weight: .semibold, design: .monospaced))
                            .foregroundStyle(PaneTheme.color(preset.vtTheme.palette.count > 2 ? preset.vtTheme.palette[2] : preset.vtTheme.foreground))
                        Text("~/dev/kore")
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(PaneTheme.color(preset.vtTheme.palette.count > 4 ? preset.vtTheme.palette[4] : preset.vtTheme.foreground))
                    }
                    HStack(spacing: 3.5) {
                        ForEach(Array(swatches.enumerated()), id: \.offset) { _, color in
                            Circle()
                                .fill(PaneTheme.color(color))
                                .frame(width: 7, height: 7)
                        }
                    }
                    .padding(.top, 3)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(bg, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .strokeBorder(
                            isSelected
                                ? Color.accentColor
                                : (isHovered ? Color.accentColor.opacity(0.45) : Color.primary.opacity(0.14)),
                            lineWidth: isSelected ? 2.2 : 1
                        )
                )
                .scaleEffect(isHovered && !isSelected && !reduceMotion ? 1.02 : 1.0)
                .animation(reduceMotion ? nil : .snappy(duration: 0.16), value: isHovered)

                HStack {
                    Text(preset.name)
                        .font(.system(size: 12, weight: isSelected ? .semibold : .regular))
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
            .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.97))
        .onHover { hovering in
            hoveredThemeID = hovering ? preset.id : (hoveredThemeID == preset.id ? nil : hoveredThemeID)
        }
    }
}
#endif
