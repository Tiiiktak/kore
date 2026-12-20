#if os(macOS)
import AppKit
import SwiftUI
import KoreDesign
import KoreTerminalCore

/// Rex-caliber Terminal Settings view (matching Rex screenshot 7):
/// - Typography card with inline Font Style, Font Size, Weight, Line Height + rolling numbers
/// - Live monospace preview card reacting in real time to font, size, weight, line height, and theme colors
/// - Collapsible Advanced font settings disclosure card
/// - Colors card (Display P3, Contrast, Force Theme Palette, Bold Bright)
/// - Remaining Terminal groups & Trusted Link Schemes
struct KoreSettingsTerminalView: View {
    @ObservedObject var store: KoreSettingsStore
    @ObservedObject private var lang = SettingsLanguageStore.shared
    @ObservedObject private var themes = KoreThemeSelectionStore.shared
    let highlightQuery: String
    let spotlightID: String?

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var advancedFontsExpanded = false
    @State private var hoveringAdvancedRow = false
    @State private var fontPanelDelegate: KoreFontPanelDelegate?

    private static let presetFonts: [String] = [
        "SF Mono",
        "Menlo",
        "JetBrains Mono",
        "Fira Code",
        "Monaco",
        "Cascadia Mono",
        "Hack",
        "Courier New",
    ]

    private static let handledGroups: Set<String> = [
        "typography", "advanced_fonts", "colors",
    ]

    private var remainingGroups: [KoreSettingGroupSection] {
        KoreSettingsSchema.groups(in: .terminal).filter { !Self.handledGroups.contains($0.group) }
    }

    private var activeThemePreset: KoreTerminalThemePreset {
        let targetID = colorScheme == .dark ? themes.darkThemeID : themes.lightThemeID
        return KoreTerminalThemePreset.preset(id: targetID)
            ?? KoreTerminalThemePreset.all.first(where: { $0.isDark == (colorScheme == .dark) })
            ?? KoreTerminalThemePreset.all[0]
    }

    private var fontFamily: String {
        let raw = store.string(forKey: "terminal.typography.font").trimmingCharacters(in: .whitespacesAndNewlines)
        return raw.isEmpty ? "SF Mono" : raw
    }

    private var fontSize: Double {
        store.number(forKey: "terminal.typography.size")
    }

    private var fontStyle: String {
        let raw = store.string(forKey: "terminal.typography.style")
        return raw.isEmpty ? "Regular" : raw
    }

    private var lineHeightPercent: Double {
        store.number(forKey: "terminal.typography.line_height")
    }

    private var numericWeight: Int {
        switch fontStyle.lowercased() {
        case "medium": return 500
        case "semibold": return 600
        case "bold": return 700
        default: return 400
        }
    }

    private var swiftUIFontWeight: Font.Weight {
        switch fontStyle.lowercased() {
        case "medium": return .medium
        case "semibold": return .semibold
        case "bold": return .bold
        default: return .regular
        }
    }

    private var isItalicStyle: Bool {
        fontStyle.lowercased().contains("italic")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            typographySection
                .settingsStaggeredCard(index: 0)

            advancedFontsDisclosureCard
                .settingsStaggeredCard(index: 1)

            colorsSection
                .settingsStaggeredCard(index: 2)

            ForEach(Array(remainingGroups.enumerated()), id: \.element.id) { idx, group in
                VStack(alignment: .leading, spacing: 8) {
                    SettingsSectionHeader(title: SettingsL10n.groupTitle(tab: .terminal, group: group.group))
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
                .settingsStaggeredCard(index: min(idx + 3, 7))
            }

            trustedLinksCard
                .settingsStaggeredCard(index: 7)
        }
        .id("terminal-lang-\(lang.resolvedLanguageCode)")
    }

    // MARK: - Typography Card + Live Monospace Preview (Rex Screenshot 7)

    private var typographySection: some View {
        let styleBinding = Binding<String>(
            get: { fontStyle },
            set: { store.setString($0, forKey: "terminal.typography.style") }
        )
        let sizeBinding = Binding<Double>(
            get: { fontSize },
            set: { store.setNumber($0, forKey: "terminal.typography.size") }
        )
        let lineHeightBinding = Binding<Double>(
            get: { lineHeightPercent },
            set: { store.setNumber($0, forKey: "terminal.typography.line_height") }
        )

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.terminal.typography.section"))
            SettingsGroupedCard(padding: 16) {
                // Row 1: Terminal font + family name + Choose...
                HStack(spacing: 10) {
                    Text(koreHighlightedText(SettingsL10n.tr("settings.terminal.typography.font"), query: highlightQuery))
                        .font(.system(size: 13))
                    Spacer(minLength: 8)
                    Text(fontFamily)
                        .font(.custom(fontFamily, size: 13))
                        .foregroundStyle(.primary)
                        .lineLimit(1)

                    Menu {
                        ForEach(Self.presetFonts, id: \.self) { family in
                            Button {
                                store.setString(family, forKey: "terminal.typography.font")
                            } label: {
                                if family == fontFamily {
                                    Label(family, systemImage: "checkmark")
                                } else {
                                    Text(family)
                                }
                            }
                        }
                        Divider()
                        Button(SettingsL10n.tr("settings.terminal.typography.system_panel")) {
                            openSystemFontPanel()
                        }
                    } label: {
                        Text(SettingsL10n.tr("settings.terminal.typography.choose"))
                            .font(.system(size: 12, weight: .medium))
                            .padding(.horizontal, 10)
                            .padding(.vertical, 4)
                            .background(
                                Capsule().fill(colorScheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.06))
                            )
                    }
                    .menuStyle(.borderlessButton)
                    .fixedSize()
                }
                .id("terminal.typography.font")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "terminal.typography.font"))

                SettingsCardDivider(verticalPadding: 12)

                // Row 2: 4-column inline controls (Font style | Font size | Weight | Line height)
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .top, spacing: 12) {
                        fontStyleColumn(binding: styleBinding)
                        columnDivider
                        fontSizeColumn(binding: sizeBinding)
                        columnDivider
                        fontWeightColumn
                        columnDivider
                        lineHeightColumn(binding: lineHeightBinding)
                    }

                    VStack(alignment: .leading, spacing: 10) {
                        HStack(alignment: .top, spacing: 12) {
                            fontStyleColumn(binding: styleBinding)
                            columnDivider
                            fontSizeColumn(binding: sizeBinding)
                        }
                        HStack(alignment: .top, spacing: 12) {
                            fontWeightColumn
                            columnDivider
                            lineHeightColumn(binding: lineHeightBinding)
                        }
                    }
                }

                // Row 3: Live Monospace Preview Card
                livePreviewCard
                    .padding(.top, 14)
            }
        }
    }

    private var columnDivider: some View {
        Rectangle()
            .fill(colorScheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.07))
            .frame(width: 0.75, height: 42)
            .padding(.top, 2)
    }

    private func fontStyleColumn(binding: Binding<String>) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(SettingsL10n.tr("settings.terminal.typography.style"))
                .font(.system(size: 11.5))
                .foregroundStyle(.secondary)
            Picker("", selection: binding) {
                Text(SettingsL10n.tr("settings.terminal.typography.style_regular")).tag("Regular")
                Text(SettingsL10n.tr("settings.terminal.typography.style_medium")).tag("Medium")
                Text(SettingsL10n.tr("settings.terminal.typography.style_semibold")).tag("Semibold")
                Text(SettingsL10n.tr("settings.terminal.typography.style_bold")).tag("Bold")
                Text(SettingsL10n.tr("settings.terminal.typography.style_italic")).tag("Italic")
            }
            .labelsHidden()
            .pickerStyle(.menu)
            .frame(minWidth: 96, alignment: .leading)
        }
        .id("terminal.typography.style")
    }

    private func fontSizeColumn(binding: Binding<Double>) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(SettingsL10n.tr("settings.terminal.typography.size"))
                .font(.system(size: 11.5))
                .foregroundStyle(.secondary)
            HStack(spacing: 5) {
                HStack(spacing: 5) {
                    Text("AA")
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(.secondary)
                    SettingsNumericText(
                        text: "\(Int(fontSize.rounded()))",
                        value: fontSize,
                        font: .system(size: 12.5, weight: .medium, design: .monospaced)
                    )
                    .frame(minWidth: 20, alignment: .trailing)
                    Stepper("", value: binding, in: 6...72, step: 1)
                        .labelsHidden()
                        .controlSize(.small)
                }
                .padding(.leading, 8)
                .padding(.trailing, 3)
                .padding(.vertical, 3)
                .background(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(colorScheme == .dark ? Color.white.opacity(0.07) : Color.white)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.10), lineWidth: 0.5)
                )
                Text("pt")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
            }
        }
        .id("terminal.typography.size")
    }

    private var fontWeightColumn: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(SettingsL10n.tr("settings.terminal.typography.weight"))
                .font(.system(size: 11.5))
                .foregroundStyle(.secondary)
            HStack(spacing: 5) {
                Image(systemName: "line.3.horizontal")
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(.secondary)
                SettingsNumericText(
                    text: "\(numericWeight)",
                    value: Double(numericWeight),
                    font: .system(size: 12.5, weight: .medium, design: .monospaced),
                    color: .secondary
                )
            }
            .padding(.horizontal, 9)
            .padding(.vertical, 5)
            .background(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .fill(colorScheme == .dark ? Color.white.opacity(0.05) : Color.black.opacity(0.045))
            )
        }
    }

    private func lineHeightColumn(binding: Binding<Double>) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(SettingsL10n.tr("settings.terminal.typography.line_height"))
                .font(.system(size: 11.5))
                .foregroundStyle(.secondary)
            HStack(spacing: 5) {
                HStack(spacing: 5) {
                    Image(systemName: "arrow.up.and.down.text.horizontal")
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(.secondary)
                    SettingsNumericText(
                        text: "\(Int(lineHeightPercent.rounded()))",
                        value: lineHeightPercent,
                        font: .system(size: 12.5, weight: .medium, design: .monospaced)
                    )
                    .frame(minWidth: 24, alignment: .trailing)
                    Stepper("", value: binding, in: -20...100, step: 5)
                        .labelsHidden()
                        .controlSize(.small)
                }
                .padding(.leading, 8)
                .padding(.trailing, 3)
                .padding(.vertical, 3)
                .background(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(colorScheme == .dark ? Color.white.opacity(0.07) : Color.white)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.10), lineWidth: 0.5)
                )
                Text("%")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
            }
        }
        .id("terminal.typography.line_height")
    }

    private var livePreviewCard: some View {
        let previewPointSize = CGFloat(min(max(fontSize, 9), 26))
        let extraSpacing = max(0, previewPointSize * CGFloat(lineHeightPercent / 100.0) + 2)
        let theme = activeThemePreset.vtTheme
        let bg = PaneTheme.color(theme.background)
        let fg = PaneTheme.color(theme.foreground)
        let palette = theme.palette
        let green = palette.count > 2 ? PaneTheme.color(palette[2]) : Color.green
        let amber = palette.count > 3 ? PaneTheme.color(palette[3]) : Color.orange
        let blue = palette.count > 4 ? PaneTheme.color(palette[4]) : Color.blue
        let purple = palette.count > 5 ? PaneTheme.color(palette[5]) : Color.purple

        let baseFont: Font = {
            var f = Font.custom(fontFamily, size: previewPointSize).weight(swiftUIFontWeight)
            if isItalicStyle { f = f.italic() }
            return f
        }()

        return VStack(alignment: .leading, spacing: extraSpacing) {
            // Line 1: ~/kore ⎇ develop $ cargo test && swift test
            (
                Text("~/kore ")
                    .foregroundColor(blue)
                + Text("⎇ develop ")
                    .foregroundColor(purple)
                + Text("$ cargo test && swift test")
                    .foregroundColor(fg)
            )
            .font(baseFont)

            // Line 2: main.swift:4: warning: 'run() -> Bool' is deprecated
            (
                Text("main.swift:4: ")
                    .foregroundColor(fg)
                + Text("warning:")
                    .foregroundColor(amber)
                + Text(" 'run() -> Bool' is deprecated")
                    .foregroundColor(fg)
            )
            .font(baseFont)

            // Line 3: Build complete! (1.24 sec)
            (
                Text("Build complete!")
                    .font(Font.custom(fontFamily, size: previewPointSize).weight(.bold))
                    .foregroundColor(green)
                + Text(" (1.24 sec)")
                    .font(Font.custom(fontFamily, size: previewPointSize).italic())
                    .foregroundColor(fg.opacity(0.62))
            )
        }
        .lineLimit(2)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .background(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(bg)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.10) : Color.black.opacity(0.08), lineWidth: 0.75)
        )
        .animation(reduceMotion ? nil : .snappy(duration: 0.22), value: fontSize)
        .animation(reduceMotion ? nil : .snappy(duration: 0.22), value: lineHeightPercent)
        .animation(reduceMotion ? nil : .snappy(duration: 0.22), value: fontFamily)
    }

    // MARK: - Collapsible Advanced Font Settings

    private var advancedFontsDisclosureCard: some View {
        let advSettings = KoreSettingsSchema.groups(in: .terminal)
            .first(where: { $0.group == "advanced_fonts" })?.settings ?? []

        return SettingsGroupedCard(padding: 0) {
            Button {
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.24)) {
                    advancedFontsExpanded.toggle()
                }
            } label: {
                HStack {
                    Text(SettingsL10n.tr("settings.terminal.typography.advanced_toggle"))
                        .font(.system(size: 13))
                        .foregroundStyle(.primary)
                    Spacer()
                    Image(systemName: "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.secondary)
                        .rotationEffect(.degrees(advancedFontsExpanded ? 90 : 0))
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 12)
                .background(
                    hoveringAdvancedRow
                        ? (colorScheme == .dark ? Color.white.opacity(0.04) : Color.black.opacity(0.025))
                        : Color.clear
                )
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .onHover { hoveringAdvancedRow = $0 }

            if advancedFontsExpanded {
                VStack(alignment: .leading, spacing: 0) {
                    SettingsCardDivider(verticalPadding: 0)
                        .padding(.horizontal, 14)
                    ForEach(Array(advSettings.enumerated()), id: \.element.id) { idx, descriptor in
                        if idx > 0 {
                            SettingsCardDivider()
                                .padding(.horizontal, 14)
                        }
                        KoreSettingRowView(
                            descriptor: descriptor,
                            store: store,
                            highlightQuery: highlightQuery,
                            isSpotlighted: spotlightID == descriptor.key
                        )
                        .padding(.horizontal, 14)
                        .padding(.vertical, idx == 0 ? 10 : 0)
                        .id(descriptor.key)
                    }
                }
                .padding(.bottom, 10)
                .transition(.opacity.combined(with: .move(edge: .top)))
            }
        }
        .onChange(of: spotlightID) { _, newID in
            if let newID, newID.hasPrefix("terminal.advanced_fonts.") {
                advancedFontsExpanded = true
            }
        }
    }

    // MARK: - Colors Card (Rex Screenshot 7)

    private var colorsSection: some View {
        let orderedKeys = [
            "terminal.colors.display_p3",
            "terminal.colors.contrast",
            "terminal.colors.palette",
            "terminal.colors.bold_bright",
        ]
        let descriptors = orderedKeys.compactMap { KoreSettingsSchema.descriptor(forKey: $0) }

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.terminal.colors.section"))
            SettingsGroupedCard {
                ForEach(Array(descriptors.enumerated()), id: \.element.id) { idx, descriptor in
                    if idx > 0 {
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
    }

    // MARK: - Trusted Link Schemes Card

    private var trustedLinksCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(
                title: SettingsL10n.tr("settings.terminal.trusted_links.section"),
                subtitle: SettingsL10n.tr("settings.terminal.trusted_links.footer")
            )
            SettingsGroupedCard {
                KoreSettingsTrustedLinksContent()
            }
        }
        .id("terminal.trusted_links.list")
        .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "terminal.trusted_links.list"))
    }

    // MARK: - System Font Panel

    private func openSystemFontPanel() {
        let manager = NSFontManager.shared
        let current = NSFont(name: fontFamily, size: CGFloat(fontSize))
            ?? NSFont.monospacedSystemFont(ofSize: CGFloat(fontSize), weight: .regular)
        let delegate = KoreFontPanelDelegate { newFont in
            if let family = newFont.familyName, !family.isEmpty {
                store.setString(family, forKey: "terminal.typography.font")
            }
            store.setNumber(Double(newFont.pointSize.rounded()), forKey: "terminal.typography.size")
        }
        fontPanelDelegate = delegate
        manager.target = delegate
        manager.action = #selector(KoreFontPanelDelegate.changeFont(_:))
        manager.setSelectedFont(current, isMultiple: false)
        manager.orderFrontFontPanel(nil)
    }
}

private final class KoreFontPanelDelegate: NSObject {
    private let onFontChange: @MainActor (NSFont) -> Void

    init(onFontChange: @escaping @MainActor (NSFont) -> Void) {
        self.onFontChange = onFontChange
    }

    @objc func changeFont(_ sender: Any?) {
        guard let manager = sender as? NSFontManager else { return }
        let base = manager.selectedFont ?? NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        let converted = manager.convert(base)
        Task { @MainActor in
            onFontChange(converted)
        }
    }
}
#endif
