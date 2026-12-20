#if os(macOS)
import SwiftUI
import KoreDesign

/// Rex-caliber Notifications Settings view (matching Rex screenshot 8):
/// - Interactive 6-corner visual notification position grid picker with animated blue checkmark
/// - Program Activity toggles + volume slider with speaker icons & tick marks
/// - Expandable colorful status rows (Working, Blocked, Error, Done)
/// - Terminal OSC 9/777 notifications & live Desktop/Webhook testing
struct KoreSettingsNotificationsView: View {
    @ObservedObject var store: KoreSettingsStore
    @ObservedObject private var lang = SettingsLanguageStore.shared
    let highlightQuery: String
    let spotlightID: String?

    @Namespace private var gridNamespace
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @State private var hoveredPosition: String?
    @State private var expandedStatusKey: String?
    @State private var hoveredStatusKey: String?

    private static let topPositions = ["top_left", "top_center", "top_right"]
    private static let bottomPositions = ["bottom_left", "bottom_center", "bottom_right"]

    private struct StatusRowSpec: Identifiable {
        let key: String
        let titleKey: String
        let symbol: String
        let tint: Color
        var id: String { key }
    }

    private static let statusSpecs: [StatusRowSpec] = [
        StatusRowSpec(
            key: "notifications.activity.status_working",
            titleKey: "settings.notifications.status.working",
            symbol: "ellipsis",
            tint: Color(red: 0.22, green: 0.56, blue: 0.99)
        ),
        StatusRowSpec(
            key: "notifications.activity.status_blocked",
            titleKey: "settings.notifications.status.blocked",
            symbol: "nosign",
            tint: Color(red: 0.96, green: 0.64, blue: 0.08)
        ),
        StatusRowSpec(
            key: "notifications.activity.status_error",
            titleKey: "settings.notifications.status.error",
            symbol: "exclamationmark.triangle.fill",
            tint: Color(red: 0.93, green: 0.28, blue: 0.25)
        ),
        StatusRowSpec(
            key: "notifications.activity.status_done",
            titleKey: "settings.notifications.status.done",
            symbol: "checkmark",
            tint: Color(red: 0.18, green: 0.78, blue: 0.42)
        ),
    ]

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            inAppPositionSection
                .settingsStaggeredCard(index: 0)

            programActivitySection
                .settingsStaggeredCard(index: 1)

            statusDrillDownSection
                .settingsStaggeredCard(index: 2)

            terminalNotificationsSection
                .settingsStaggeredCard(index: 3)

            testingSection
                .settingsStaggeredCard(index: 4)
        }
        .id("notifications-lang-\(lang.resolvedLanguageCode)")
    }

    // MARK: - 1. In-App Notifications + 6-Corner Visual Grid Picker (Rex Screenshot 8)

    private var inAppPositionSection: some View {
        let currentPos = store.choice(forKey: "notifications.overview.position")
        let positionSubtitle = SettingsL10n.tr("settings.notifications.position.displayed_\(currentPos)")

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.notifications.inapp.section"))
            SettingsGroupedCard(padding: 16) {
                HStack(alignment: .center, spacing: 16) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(koreHighlightedText(SettingsL10n.tr("settings.notifications.position.title"), query: highlightQuery))
                            .font(.system(size: 13.5, weight: .regular))
                        Text(positionSubtitle)
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                            .contentTransition(.opacity)
                            .animation(reduceMotion ? nil : .easeInOut(duration: 0.16), value: currentPos)
                    }
                    Spacer(minLength: 12)
                    sixCornerPositionGrid(selected: currentPos)
                }
            }
            .id("notifications.overview.position")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "notifications.overview.position"))
        }
    }

    private func sixCornerPositionGrid(selected: String) -> some View {
        VStack(spacing: 18) {
            HStack(spacing: 8) {
                ForEach(Self.topPositions, id: \.self) { pos in
                    positionSlot(pos, isSelected: selected == pos)
                }
            }
            HStack(spacing: 8) {
                ForEach(Self.bottomPositions, id: \.self) { pos in
                    positionSlot(pos, isSelected: selected == pos)
                }
            }
        }
        .padding(8)
        .background(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .fill(colorScheme == .dark ? Color(red: 0.13, green: 0.14, blue: 0.17) : Color.white)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.11) : Color.black.opacity(0.08), lineWidth: 0.75)
        )
        .shadow(color: Color.black.opacity(colorScheme == .dark ? 0.25 : 0.05), radius: 2, y: 1)
    }

    private func positionSlot(_ pos: String, isSelected: Bool) -> some View {
        let isHovered = hoveredPosition == pos && !isSelected
        return Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.24, extraBounce: 0.08)) {
                store.setChoice(pos, forKey: "notifications.overview.position")
            }
        } label: {
            ZStack {
                Capsule()
                    .fill(
                        isHovered
                            ? (colorScheme == .dark ? Color.white.opacity(0.16) : Color.black.opacity(0.10))
                            : (colorScheme == .dark ? Color.white.opacity(0.09) : Color.black.opacity(0.055))
                    )
                if isSelected {
                    Capsule()
                        .fill(Color.accentColor)
                        .overlay(
                            Image(systemName: "checkmark")
                                .font(.system(size: 9.5, weight: .bold))
                                .foregroundStyle(.white)
                        )
                        .matchedGeometryEffect(id: "notif-grid-check", in: gridNamespace)
                }
            }
            .frame(width: 28, height: 16)
            .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.92))
        .onHover { hovering in
            withAnimation(.easeOut(duration: 0.12)) {
                hoveredPosition = hovering ? pos : (hoveredPosition == pos ? nil : hoveredPosition)
            }
        }
        .accessibilityLabel(SettingsL10n.choiceLabel(forKey: "notifications.overview.position", choice: pos))
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }

    // MARK: - 2. Program Activity Toggles + Volume Slider (Rex Screenshot 8)

    private var programActivitySection: some View {
        let soundEnabled = store.bool(forKey: "notifications.activity.sounds")
        let volume = store.number(forKey: "notifications.activity.sound_volume")
        let volumeBinding = Binding<Double>(
            get: { store.number(forKey: "notifications.activity.sound_volume") },
            set: { store.setNumber($0, forKey: "notifications.activity.sound_volume") }
        )

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(
                title: SettingsL10n.tr("settings.notifications.activity.section"),
                subtitle: SettingsL10n.tr("settings.notifications.activity.subtitle")
            )
            SettingsGroupedCard {
                activityToggleRow(key: "notifications.activity.tab_activity")
                SettingsCardDivider()
                activityToggleRow(key: "notifications.activity.idle_in_activity")
                SettingsCardDivider()
                activityToggleRow(key: "notifications.activity.system_notifications")
                SettingsCardDivider()
                activityToggleRow(key: "notifications.activity.dock_badge")
                SettingsCardDivider()
                activityToggleRow(key: "notifications.activity.sounds")
                SettingsCardDivider()

                // Sound Volume with speaker icons + tick marks (Rex Screenshot 8)
                HStack(spacing: 12) {
                    Text(koreHighlightedText(SettingsL10n.tr("settings.notifications.activity.volume"), query: highlightQuery))
                        .font(.system(size: 13))
                    Spacer(minLength: 10)
                    HStack(spacing: 8) {
                        Image(systemName: "speaker.fill")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                        VStack(spacing: 2) {
                            Slider(value: volumeBinding, in: 0...1, step: 0.05)
                                .frame(width: 152)
                            HStack {
                                ForEach(0..<9, id: \.self) { _ in
                                    Circle()
                                        .fill(Color.secondary.opacity(0.32))
                                        .frame(width: 2, height: 2)
                                    if true {
                                        Spacer(minLength: 0)
                                    }
                                }
                                Circle()
                                    .fill(Color.secondary.opacity(0.32))
                                    .frame(width: 2, height: 2)
                            }
                            .padding(.horizontal, 6)
                        }
                        Image(systemName: "speaker.wave.3.fill")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                        SettingsNumericText(
                            text: "\(Int((volume * 100).rounded()))%",
                            value: (volume * 100).rounded(),
                            font: .system(size: 11.5, weight: .medium, design: .monospaced),
                            color: .secondary
                        )
                        .frame(width: 38, alignment: .trailing)
                    }
                    .opacity(soundEnabled ? 1.0 : 0.45)
                    .disabled(!soundEnabled)
                }
                .id("notifications.activity.sound_volume")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "notifications.activity.sound_volume"))
            }
        }
    }

    private func activityToggleRow(key: String) -> some View {
        let binding = Binding<Bool>(
            get: { store.bool(forKey: key) },
            set: { store.setBool($0, forKey: key) }
        )
        let title = SettingsL10n.tr("schema.key.\(key).title")
        return Toggle(isOn: binding) {
            Text(koreHighlightedText(title, query: highlightQuery))
                .font(.system(size: 13))
        }
        .toggleStyle(.switch)
        .id(key)
        .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == key))
    }

    // MARK: - 3. Per-Status Expandable Drill-Down Rows (Working / Blocked / Error / Done)

    private var statusDrillDownSection: some View {
        SettingsGroupedCard(padding: 0) {
            ForEach(Array(Self.statusSpecs.enumerated()), id: \.element.id) { idx, spec in
                if idx > 0 {
                    SettingsCardDivider(verticalPadding: 0)
                        .padding(.horizontal, 14)
                }
                statusExpandableRow(spec)
            }
        }
    }

    private func statusExpandableRow(_ spec: StatusRowSpec) -> some View {
        let value = store.activityStatus(forKey: spec.key)
        let isExpanded = expandedStatusKey == spec.key
        let isHovered = hoveredStatusKey == spec.key
        let soundNames: [String] = {
            if case .activityStatus(let names, _, _) = KoreSettingsSchema.descriptor(forKey: spec.key)?.kind {
                return names
            }
            return ["attention", "warning", "error", "success", "ready", "loading", "tap"]
        }()

        return VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.24)) {
                    expandedStatusKey = isExpanded ? nil : spec.key
                }
            } label: {
                HStack(spacing: 12) {
                    ZStack {
                        Circle()
                            .fill(spec.tint)
                            .frame(width: 26, height: 26)
                        Image(systemName: spec.symbol)
                            .font(.system(size: 12, weight: .bold))
                            .foregroundStyle(.white)
                    }
                    VStack(alignment: .leading, spacing: 2) {
                        Text(koreHighlightedText(SettingsL10n.tr(spec.titleKey), query: highlightQuery))
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(.primary)
                        Text(channelSummary(for: value))
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Image(systemName: "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.secondary)
                        .rotationEffect(.degrees(isExpanded ? 90 : 0))
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(
                    isHovered
                        ? (colorScheme == .dark ? Color.white.opacity(0.04) : Color.black.opacity(0.025))
                        : Color.clear
                )
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .onHover { hovering in
                hoveredStatusKey = hovering ? spec.key : (hoveredStatusKey == spec.key ? nil : hoveredStatusKey)
            }

            if isExpanded {
                VStack(alignment: .leading, spacing: 9) {
                    Toggle(SettingsL10n.tr("settings.notifications.status.toggle_tabs"), isOn: statusChannelBinding(key: spec.key, keyPath: \.tabs))
                        .toggleStyle(.switch)
                    Toggle(SettingsL10n.tr("settings.notifications.status.toggle_notifications"), isOn: statusChannelBinding(key: spec.key, keyPath: \.notifications))
                        .toggleStyle(.switch)
                    Toggle(SettingsL10n.tr("settings.notifications.status.toggle_badge"), isOn: statusChannelBinding(key: spec.key, keyPath: \.dockBadge))
                        .toggleStyle(.switch)
                    Toggle(SettingsL10n.tr("settings.notifications.status.toggle_sound"), isOn: statusChannelBinding(key: spec.key, keyPath: \.sound))
                        .toggleStyle(.switch)
                    HStack {
                        Text(SettingsL10n.tr("settings.notifications.status.sound_picker"))
                            .font(.system(size: 12.5))
                            .foregroundStyle(value.sound ? .primary : .secondary)
                        Spacer()
                        Picker("", selection: Binding<String>(
                            get: { store.activityStatus(forKey: spec.key).soundName },
                            set: { next in
                                var updated = store.activityStatus(forKey: spec.key)
                                updated.soundName = next
                                store.setActivityStatus(updated, forKey: spec.key)
                            }
                        )) {
                            ForEach(soundNames, id: \.self) { name in
                                Text(SettingsL10n.choiceLabel(forKey: spec.key, choice: name)).tag(name)
                            }
                        }
                        .labelsHidden()
                        .pickerStyle(.menu)
                        .frame(maxWidth: 160, alignment: .trailing)
                        .disabled(!value.sound)
                    }
                }
                .font(.system(size: 12.5))
                .padding(.leading, 52)
                .padding(.trailing, 14)
                .padding(.bottom, 12)
                .padding(.top, 2)
                .transition(.opacity.combined(with: .move(edge: .top)))
            }
        }
        .id(spec.key)
        .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == spec.key))
        .onChange(of: spotlightID) { _, newID in
            if newID == spec.key {
                expandedStatusKey = spec.key
            }
        }
    }

    private func statusChannelBinding(
        key: String,
        keyPath: WritableKeyPath<KoreActivityStatusValue, Bool>
    ) -> Binding<Bool> {
        Binding<Bool>(
            get: { store.activityStatus(forKey: key)[keyPath: keyPath] },
            set: { newValue in
                var updated = store.activityStatus(forKey: key)
                updated[keyPath: keyPath] = newValue
                updated.enabled = updated.tabs || updated.notifications || updated.dockBadge || updated.sound
                store.setActivityStatus(updated, forKey: key)
            }
        )
    }

    private func channelSummary(for value: KoreActivityStatusValue) -> String {
        var active: [String] = []
        if value.tabs { active.append(SettingsL10n.tr("settings.notifications.status.ch_tabs")) }
        if value.notifications { active.append(SettingsL10n.tr("settings.notifications.status.ch_notifications")) }
        if value.dockBadge { active.append(SettingsL10n.tr("settings.notifications.status.ch_badge")) }
        if value.sound { active.append(SettingsL10n.tr("settings.notifications.status.ch_sound")) }
        if active.isEmpty {
            return SettingsL10n.tr("settings.notifications.status.off")
        }
        let sep = lang.isChinese ? "、" : ", "
        return active.joined(separator: sep)
    }

    // MARK: - 4. Terminal Native Notifications

    private var terminalNotificationsSection: some View {
        let key = "notifications.macos.terminal_notifications"
        let binding = Binding<Bool>(
            get: { store.bool(forKey: key) },
            set: { store.setBool($0, forKey: key) }
        )
        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.groupTitle(tab: .notifications, group: "macos"))
            SettingsGroupedCard {
                Toggle(isOn: binding) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(koreHighlightedText(SettingsL10n.tr("schema.key.\(key).title"), query: highlightQuery))
                            .font(.system(size: 13))
                        Text(SettingsL10n.tr("schema.key.\(key).desc"))
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                }
                .toggleStyle(.switch)
            }
            .id(key)
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == key))
        }
    }

    // MARK: - 5. Notification Testing Card

    private var testingSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.notifications.test.section"))
            SettingsGroupedCard {
                KoreSettingsNotificationsTestingContent()
            }
        }
        .id("notifications.test")
        .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "notifications.test"))
    }
}
#endif
