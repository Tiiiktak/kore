#if os(macOS)
import SwiftUI
import KoreDesign

/// Rex-caliber Interface Settings view (matching Rex screenshot 6):
/// - Visual miniature macOS window preview tiles for Auto / Light / Dark color scheme
/// - Visual Classic / Liquid Glass preview tiles with double-ring blue selection
/// - Tint with theme toggle
/// - Icon+label sliding segmented Toolbar layout & Pane style pickers
/// - Remaining Interface settings & live Material Fine-Tuning sliders
struct KoreSettingsInterfaceView: View {
    @ObservedObject var store: KoreSettingsStore
    @ObservedObject private var lang = SettingsLanguageStore.shared
    @ObservedObject private var advanced = KoreAdvancedAppearanceStore.shared
    let highlightQuery: String
    let spotlightID: String?

    @Namespace private var schemeNamespace
    @Namespace private var styleNamespace
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @State private var hoveredScheme: String?
    @State private var hoveredStyle: String?

    private static let handledGroups: Set<String> = [
        "appearance", "toolbar", "panes", "app_icon", "launch",
    ]

    private var remainingGroups: [KoreSettingGroupSection] {
        KoreSettingsSchema.groups(in: .interface).filter { !Self.handledGroups.contains($0.group) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            appearanceSection
                .settingsStaggeredCard(index: 0)

            toolbarSection
                .settingsStaggeredCard(index: 1)

            panesSection
                .settingsStaggeredCard(index: 2)

            materialFineTuningSection
                .settingsStaggeredCard(index: 3)

            ForEach(Array(remainingGroups.enumerated()), id: \.element.id) { idx, group in
                VStack(alignment: .leading, spacing: 8) {
                    SettingsSectionHeader(title: SettingsL10n.groupTitle(tab: .interface, group: group.group))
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
                .settingsStaggeredCard(index: min(idx + 4, 7))
            }
        }
        .id("interface-lang-\(lang.resolvedLanguageCode)")
    }

    // MARK: - Appearance Card (Color Scheme + Interface Style + Tint)

    private var appearanceSection: some View {
        let currentScheme = store.choice(forKey: "interface.appearance.scheme")
        let currentStyle = store.choice(forKey: "interface.appearance.style")
        let tintBinding = Binding<Bool>(
            get: { store.bool(forKey: "interface.appearance.tint") },
            set: { store.setBool($0, forKey: "interface.appearance.tint") }
        )

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.interface.appearance.section"))
            SettingsGroupedCard(padding: 16) {
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .top, spacing: 18) {
                        colorSchemePickerBlock(currentScheme: currentScheme)
                        Rectangle()
                            .fill(colorScheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.08))
                            .frame(width: 0.75, height: 84)
                            .padding(.top, 16)
                        interfaceStylePickerBlock(currentStyle: currentStyle)
                    }

                    VStack(alignment: .leading, spacing: 14) {
                        colorSchemePickerBlock(currentScheme: currentScheme)
                        SettingsCardDivider(verticalPadding: 2)
                        interfaceStylePickerBlock(currentStyle: currentStyle)
                    }
                }
                .id("interface.appearance.scheme")

                SettingsCardDivider(verticalPadding: 12)

                Toggle(isOn: tintBinding) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(koreHighlightedText(SettingsL10n.tr("settings.interface.appearance.tint"), query: highlightQuery))
                            .font(.system(size: 13))
                        Text(SettingsL10n.tr("settings.interface.appearance.tint_desc"))
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                }
                .toggleStyle(.switch)
                .id("interface.appearance.tint")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "interface.appearance.tint"))
            }
        }
    }

    private func colorSchemePickerBlock(currentScheme: String) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(SettingsL10n.tr("settings.interface.appearance.color_scheme"))
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(.secondary)

            HStack(spacing: 12) {
                schemePreviewTile(
                    value: "auto",
                    title: SettingsL10n.tr("settings.interface.appearance.scheme_auto"),
                    isSelected: currentScheme == "auto"
                )
                schemePreviewTile(
                    value: "light",
                    title: SettingsL10n.tr("settings.interface.appearance.scheme_light"),
                    isSelected: currentScheme == "light"
                )
                schemePreviewTile(
                    value: "dark",
                    title: SettingsL10n.tr("settings.interface.appearance.scheme_dark"),
                    isSelected: currentScheme == "dark"
                )
            }
        }
    }

    private func schemePreviewTile(value: String, title: String, isSelected: Bool) -> some View {
        let isHovered = hoveredScheme == value
        return Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.24, extraBounce: 0.05)) {
                store.setChoice(value, forKey: "interface.appearance.scheme")
            }
        } label: {
            VStack(spacing: 6) {
                ZStack {
                    wallpaperTileBackground
                    miniMacWindowPreview(mode: value)
                        .padding(.horizontal, 11)
                        .padding(.top, 9)
                        .padding(.bottom, 7)
                }
                .frame(width: 68, height: 50)
                .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
                .overlay(selectionRing(isSelected: isSelected, isHovered: isHovered, namespace: schemeNamespace, id: "scheme-ring"))
                .scaleEffect(isHovered && !isSelected && !reduceMotion ? 1.03 : 1.0)
                .animation(reduceMotion ? nil : .snappy(duration: 0.18), value: isHovered)

                Text(title)
                    .font(.system(size: 11.5, weight: isSelected ? .semibold : .regular))
                    .foregroundStyle(isSelected ? .primary : .secondary)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.96))
        .onHover { hovering in
            hoveredScheme = hovering ? value : (hoveredScheme == value ? nil : hoveredScheme)
        }
        .accessibilityLabel(title)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }

    private func interfaceStylePickerBlock(currentStyle: String) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(SettingsL10n.tr("settings.interface.appearance.style"))
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(.secondary)

            HStack(spacing: 12) {
                stylePreviewTile(
                    value: "classic",
                    title: SettingsL10n.tr("settings.interface.appearance.style_classic"),
                    isSelected: currentStyle == "classic"
                )
                stylePreviewTile(
                    value: "glass",
                    title: SettingsL10n.tr("settings.interface.appearance.style_glass"),
                    isSelected: currentStyle == "glass"
                )
            }
        }
        .id("interface.appearance.style")
    }

    private func stylePreviewTile(value: String, title: String, isSelected: Bool) -> some View {
        let isHovered = hoveredStyle == value
        let isGlass = value == "glass"
        return Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.24, extraBounce: 0.05)) {
                store.setChoice(value, forKey: "interface.appearance.style")
            }
        } label: {
            VStack(spacing: 6) {
                ZStack {
                    wallpaperTileBackground
                    if isGlass {
                        Circle()
                            .fill(
                                LinearGradient(
                                    colors: [Color.white.opacity(0.68), Color.white.opacity(0.32)],
                                    startPoint: .topLeading,
                                    endPoint: .bottomTrailing
                                )
                            )
                            .frame(width: 30, height: 30)
                            .overlay(
                                Circle()
                                    .strokeBorder(
                                        LinearGradient(
                                            colors: [Color.white.opacity(0.95), Color.white.opacity(0.25)],
                                            startPoint: .topLeading,
                                            endPoint: .bottomTrailing
                                        ),
                                        lineWidth: 1.25
                                    )
                            )
                            .shadow(color: Color.black.opacity(0.18), radius: 4, y: 2)
                    } else {
                        Circle()
                            .fill(Color.white)
                            .frame(width: 30, height: 30)
                            .shadow(color: Color.black.opacity(0.18), radius: 3, y: 1.5)
                    }
                }
                .frame(width: 68, height: 50)
                .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
                .overlay(selectionRing(isSelected: isSelected, isHovered: isHovered, namespace: styleNamespace, id: "style-ring"))
                .scaleEffect(isHovered && !isSelected && !reduceMotion ? 1.03 : 1.0)
                .animation(reduceMotion ? nil : .snappy(duration: 0.18), value: isHovered)

                Text(title)
                    .font(.system(size: 11.5, weight: isSelected ? .semibold : .regular))
                    .foregroundStyle(isSelected ? .primary : .secondary)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.96))
        .onHover { hovering in
            hoveredStyle = hovering ? value : (hoveredStyle == value ? nil : hoveredStyle)
        }
        .accessibilityLabel(title)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }

    private var wallpaperTileBackground: some View {
        ZStack {
            LinearGradient(
                colors: [
                    Color(red: 0.04, green: 0.45, blue: 0.95),
                    Color(red: 0.02, green: 0.30, blue: 0.78),
                ],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
            // Subtle macOS Sequoia/Tahoe diagonal ribbon highlights
            Path { path in
                path.move(to: CGPoint(x: -10, y: 42))
                path.addLine(to: CGPoint(x: 42, y: -10))
                path.addLine(to: CGPoint(x: 68, y: -10))
                path.addLine(to: CGPoint(x: 16, y: 56))
                path.closeSubpath()
            }
            .fill(Color.cyan.opacity(0.28))
            Path { path in
                path.move(to: CGPoint(x: 36, y: 58))
                path.addLine(to: CGPoint(x: 78, y: 8))
                path.addLine(to: CGPoint(x: 84, y: 38))
                path.closeSubpath()
            }
            .fill(Color.white.opacity(0.16))
        }
    }

    @ViewBuilder
    private func miniMacWindowPreview(mode: String) -> some View {
        if mode == "auto" {
            ZStack {
                miniWindowFrame(isDark: false)
                miniWindowFrame(isDark: true)
                    .mask(
                        GeometryReader { geo in
                            Path { p in
                                p.move(to: CGPoint(x: geo.size.width * 0.62, y: 0))
                                p.addLine(to: CGPoint(x: geo.size.width, y: 0))
                                p.addLine(to: CGPoint(x: geo.size.width, y: geo.size.height))
                                p.addLine(to: CGPoint(x: geo.size.width * 0.38, y: geo.size.height))
                                p.closeSubpath()
                            }
                            .fill(Color.black)
                        }
                    )
            }
        } else {
            miniWindowFrame(isDark: mode == "dark")
        }
    }

    private func miniWindowFrame(isDark: Bool) -> some View {
        VStack(spacing: 3) {
            HStack(spacing: 2) {
                Circle().fill(Color(red: 1.0, green: 0.37, blue: 0.34)).frame(width: 3.2, height: 3.2)
                Circle().fill(Color(red: 1.0, green: 0.74, blue: 0.18)).frame(width: 3.2, height: 3.2)
                Circle().fill(Color(red: 0.16, green: 0.79, blue: 0.25)).frame(width: 3.2, height: 3.2)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 4)
            .padding(.top, 3.5)

            VStack(spacing: 2.5) {
                RoundedRectangle(cornerRadius: 2, style: .continuous)
                    .fill(isDark ? Color.white.opacity(0.08) : Color.black.opacity(0.055))
                    .frame(height: 9)
                HStack(spacing: 2.5) {
                    RoundedRectangle(cornerRadius: 2, style: .continuous)
                        .fill(isDark ? Color.white.opacity(0.08) : Color.black.opacity(0.055))
                    RoundedRectangle(cornerRadius: 2, style: .continuous)
                        .fill(isDark ? Color.white.opacity(0.08) : Color.black.opacity(0.055))
                }
            }
            .padding(.horizontal, 4)
            .padding(.bottom, 3.5)
        }
        .background(isDark ? Color(red: 0.11, green: 0.12, blue: 0.15) : Color(white: 0.98))
        .clipShape(RoundedRectangle(cornerRadius: 5, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 5, style: .continuous)
                .strokeBorder(isDark ? Color.white.opacity(0.14) : Color.black.opacity(0.10), lineWidth: 0.5)
        )
        .shadow(color: Color.black.opacity(0.22), radius: 2.5, y: 1)
    }

    @ViewBuilder
    private func selectionRing(
        isSelected: Bool,
        isHovered: Bool,
        namespace: Namespace.ID,
        id: String
    ) -> some View {
        if isSelected {
            RoundedRectangle(cornerRadius: 13, style: .continuous)
                .strokeBorder(Color.accentColor, lineWidth: 2.5)
                .padding(-3.5)
                .matchedGeometryEffect(id: id, in: namespace)
        } else if isHovered {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.accentColor.opacity(0.35), lineWidth: 1.5)
                .padding(-2)
        }
    }

    // MARK: - Toolbar Card

    private var toolbarSection: some View {
        let layoutBinding = Binding<String>(
            get: { store.choice(forKey: "interface.toolbar.layout") },
            set: { store.setChoice($0, forKey: "interface.toolbar.layout") }
        )
        let behaviorBinding = Binding<String>(
            get: { store.choice(forKey: "interface.toolbar.auto_hide_toolbar") },
            set: { store.setChoice($0, forKey: "interface.toolbar.auto_hide_toolbar") }
        )

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.interface.toolbar.section"))
            SettingsGroupedCard {
                HStack(spacing: 12) {
                    Text(koreHighlightedText(SettingsL10n.tr("settings.interface.toolbar.layout"), query: highlightQuery))
                        .font(.system(size: 13))
                    Spacer(minLength: 8)
                    SettingsSlidingSegmentedPicker(
                        options: [
                            SettingsSegmentOption(value: "above", title: SettingsL10n.tr("settings.interface.toolbar.above"), systemImage: "rectangle.topthird.inset.filled"),
                            SettingsSegmentOption(value: "left", title: SettingsL10n.tr("settings.interface.toolbar.left"), systemImage: "sidebar.left"),
                            SettingsSegmentOption(value: "right", title: SettingsL10n.tr("settings.interface.toolbar.right"), systemImage: "sidebar.right"),
                        ],
                        selection: layoutBinding,
                        namespaceID: "toolbar-layout-seg"
                    )
                }
                .id("interface.toolbar.layout")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "interface.toolbar.layout"))

                SettingsCardDivider()

                HStack(spacing: 12) {
                    Text(koreHighlightedText(SettingsL10n.tr("settings.interface.toolbar.behavior"), query: highlightQuery))
                        .font(.system(size: 13))
                    Spacer(minLength: 8)
                    Picker("", selection: behaviorBinding) {
                        Text(SettingsL10n.choiceLabel(forKey: "interface.toolbar.auto_hide_toolbar", choice: "always_show")).tag("always_show")
                        Text(SettingsL10n.choiceLabel(forKey: "interface.toolbar.auto_hide_toolbar", choice: "on_hover")).tag("on_hover")
                        Text(SettingsL10n.choiceLabel(forKey: "interface.toolbar.auto_hide_toolbar", choice: "hidden")).tag("hidden")
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                    .frame(maxWidth: 190, alignment: .trailing)
                }
                .id("interface.toolbar.auto_hide_toolbar")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "interface.toolbar.auto_hide_toolbar"))
            }
        }
    }

    // MARK: - Panes Card

    private var panesSection: some View {
        let densityBinding = Binding<String>(
            get: { store.choice(forKey: "interface.panes.density") },
            set: { store.setChoice($0, forKey: "interface.panes.density") }
        )
        let headerBinding = Binding<String>(
            get: { store.choice(forKey: "interface.panes.headers") },
            set: { store.setChoice($0, forKey: "interface.panes.headers") }
        )

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.interface.panes.section"))
            SettingsGroupedCard {
                HStack(spacing: 12) {
                    Text(koreHighlightedText(SettingsL10n.tr("settings.interface.panes.style"), query: highlightQuery))
                        .font(.system(size: 13))
                    Spacer(minLength: 8)
                    SettingsSlidingSegmentedPicker(
                        options: [
                            SettingsSegmentOption(value: "comfortable", title: SettingsL10n.tr("settings.interface.panes.comfortable"), systemImage: "square.grid.2x2"),
                            SettingsSegmentOption(value: "compact", title: SettingsL10n.tr("settings.interface.panes.compact"), systemImage: "rectangle.split.2x2"),
                        ],
                        selection: densityBinding,
                        namespaceID: "pane-density-seg"
                    )
                }
                .id("interface.panes.density")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "interface.panes.density"))

                SettingsCardDivider()

                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(koreHighlightedText(SettingsL10n.tr("schema.key.interface.panes.headers.title"), query: highlightQuery))
                            .font(.system(size: 13))
                        Text(SettingsL10n.tr("schema.key.interface.panes.headers.desc"))
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                    Spacer(minLength: 8)
                    Picker("", selection: headerBinding) {
                        Text(SettingsL10n.choiceLabel(forKey: "interface.panes.headers", choice: "always_show")).tag("always_show")
                        Text(SettingsL10n.choiceLabel(forKey: "interface.panes.headers", choice: "on_hover")).tag("on_hover")
                        Text(SettingsL10n.choiceLabel(forKey: "interface.panes.headers", choice: "hidden")).tag("hidden")
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                    .frame(maxWidth: 190, alignment: .trailing)
                }
                .id("interface.panes.headers")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "interface.panes.headers"))
            }
        }
    }

    // MARK: - Material Fine-Tuning Card

    private var materialFineTuningSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(
                title: SettingsL10n.tr("settings.interface.advanced.section"),
                subtitle: SettingsL10n.tr("settings.interface.advanced.footer")
            )
            SettingsGroupedCard {
                materialSliderRow(
                    title: SettingsL10n.tr("settings.interface.advanced.transparency"),
                    numericValue: (advanced.windowTransparency * 100).rounded(),
                    unit: "%",
                    value: $advanced.windowTransparency,
                    range: 0...0.85
                )
                SettingsCardDivider(verticalPadding: 8)
                materialSliderRow(
                    title: SettingsL10n.tr("settings.interface.advanced.blur"),
                    numericValue: (advanced.backgroundBlur * 100).rounded(),
                    unit: "%",
                    value: $advanced.backgroundBlur,
                    range: 0...1.0
                )
                SettingsCardDivider(verticalPadding: 8)
                materialSliderRow(
                    title: SettingsL10n.tr("settings.interface.advanced.corner_radius"),
                    numericValue: advanced.glassCornerRadius.rounded(),
                    unit: " pt",
                    value: $advanced.glassCornerRadius,
                    range: 6...24
                )
                SettingsCardDivider(verticalPadding: 8)
                materialSliderRow(
                    title: SettingsL10n.tr("settings.interface.advanced.tint_strength"),
                    numericValue: (advanced.tintStrength * 100).rounded(),
                    unit: "%",
                    value: $advanced.tintStrength,
                    range: 0...1.0
                )
                SettingsCardDivider(verticalPadding: 8)
                HStack {
                    Spacer()
                    Button(SettingsL10n.tr("settings.interface.advanced.reset")) {
                        withAnimation(reduceMotion ? nil : .snappy(duration: 0.24)) {
                            advanced.reset()
                        }
                    }
                    .controlSize(.small)
                }
            }
        }
    }

    private func materialSliderRow(
        title: String,
        numericValue: Double,
        unit: String,
        value: Binding<Double>,
        range: ClosedRange<Double>
    ) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(title)
                    .font(.system(size: 13))
                Spacer()
                SettingsNumericText(
                    text: "\(Int(numericValue))\(unit)",
                    value: numericValue,
                    font: .system(size: 12, weight: .medium, design: .monospaced),
                    color: .secondary
                )
            }
            Slider(value: value, in: range)
        }
    }
}
#endif
