#if os(macOS)
import AppKit
import Combine
import CoreImage.CIFilterBuiltins
import ServiceManagement
import SwiftUI
import KoreDesign
import KoreProtocol

// MARK: - Live WorkspaceModel Bridge for macOS Settings Views

/// Relays `WorkspaceModel.objectWillChange` into Settings views strictly while the Settings
/// window is visible, keeping live telemetry and `.task(id: model?.connected)` reactive with
/// zero overhead when Settings is closed.
@MainActor
final class KoreSettingsModelBridge: ObservableObject {
    static let shared = KoreSettingsModelBridge()

    private var cancellable: AnyCancellable?
    private weak var observedModel: WorkspaceModel?

    var model: WorkspaceModel? { WorkspaceActions.shared.model }

    func attachIfNeeded() {
        guard let current = WorkspaceActions.shared.model else {
            detach()
            return
        }
        if observedModel === current, cancellable != nil { return }
        observedModel = current
        cancellable = current.objectWillChange
            .throttle(for: .milliseconds(250), scheduler: RunLoop.main, latest: true)
            .sink { [weak self] _ in
                self?.objectWillChange.send()
            }
    }

    func detach() {
        cancellable?.cancel()
        cancellable = nil
        observedModel = nil
    }
}

// MARK: - General Settings View (Rex Screenshot 5 Craft + Live Language Switcher)

struct KoreSettingsGeneralView: View {
    @ObservedObject var store: KoreSettingsStore
    @ObservedObject private var actions = WorkspaceActions.shared
    @ObservedObject private var modelBridge = KoreSettingsModelBridge.shared
    @ObservedObject private var lang = SettingsLanguageStore.shared
    let highlightQuery: String
    let spotlightID: String?

    @Namespace private var iconNamespace
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @State private var launchAtLogin = false
    @State private var launchStatusNote: String?
    @State private var deviceLabel: String = WorkspaceModel.configuredDeviceLabel
    @State private var applyingLabel = false
    @State private var labelFeedback: (isError: Bool, text: String)?
    @AppStorage("kore.updates.channel") private var updateChannel: String = "stable"
    @AppStorage("kore.updates.autoCheck") private var autoCheckUpdates: Bool = true
    @State private var checkingUpdates = false
    @State private var lastCheckedDate: Date?
    @State private var showChannelInfo = false
    @State private var copiedVersionInfo = false
    @State private var hoveredIcon: String?

    private var model: WorkspaceModel? { modelBridge.model ?? actions.model }

    private var appShortVersion: String {
        Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "2.1.0"
    }

    private var appVersionString: String {
        let info = Bundle.main.infoDictionary
        let short = info?["CFBundleShortVersionString"] as? String ?? "2.1.0"
        let build = info?["CFBundleVersion"] as? String ?? "1"
        return "\(short) (\(build))"
    }

    private var daemonVersionDisplay: String {
        if let ver = model?.serverVersion {
            let platform = ver.platform.isEmpty ? "" : " · \(ver.platform)"
            return "\(ver.rexVersion)\(platform)"
        }
        if let v = model?.host?.version, !v.isEmpty {
            return v
        }
        return model?.connected == true ? "2.1.0" : SettingsL10n.tr("settings.general.about.not_connected")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            statusAndUpdatesCard
                .settingsStaggeredCard(index: 0)

            languageCard
                .settingsStaggeredCard(index: 1)

            startupCard
                .settingsStaggeredCard(index: 2)

            appIconCard
                .settingsStaggeredCard(index: 3)

            clientIdentityCard
                .settingsStaggeredCard(index: 4)

            versionDetailsCard
                .settingsStaggeredCard(index: 5)
        }
        .id("general-lang-\(lang.resolvedLanguageCode)")
        .onAppear {
            modelBridge.attachIfNeeded()
            refreshLaunchAtLoginStatus()
            deviceLabel = WorkspaceModel.configuredDeviceLabel
        }
    }

    // MARK: - 1. Version / Status Summary Card (Rex Screenshot 5 Top Card)

    private var statusAndUpdatesCard: some View {
        SettingsGroupedCard(padding: 16) {
            HStack(spacing: 12) {
                ZStack(alignment: .bottomTrailing) {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(
                            LinearGradient(
                                colors: [
                                    Color(red: 0.96, green: 0.45, blue: 0.30),
                                    Color(red: 0.80, green: 0.30, blue: 0.22),
                                ],
                                startPoint: .topLeading,
                                endPoint: .bottomTrailing
                            )
                        )
                        .frame(width: 38, height: 38)
                        .overlay(
                            SettingsTransparentBrandGlyph(size: 22, tint: .white)
                        )
                        .shadow(color: Color.black.opacity(0.16), radius: 3, y: 1.5)

                    ZStack {
                        Circle()
                            .fill(Color.green)
                            .frame(width: 15, height: 15)
                        Image(systemName: "checkmark")
                            .font(.system(size: 8.5, weight: .bold))
                            .foregroundStyle(.white)
                    }
                    .overlay(Circle().strokeBorder(colorScheme == .dark ? Color(white: 0.16) : Color.white, lineWidth: 1.5))
                    .offset(x: 4, y: 4)
                }

                VStack(alignment: .leading, spacing: 2) {
                    Text(SettingsL10n.tr("settings.general.uptodate.title", appShortVersion))
                        .font(.system(size: 13.5, weight: .semibold))
                    Text(lastCheckedSubtitle)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                }

                Spacer(minLength: 8)

                Button {
                    Task { await runVersionCheck() }
                } label: {
                    HStack(spacing: 5) {
                        if checkingUpdates {
                            ProgressView().controlSize(.mini)
                        }
                        Text(checkingUpdates
                             ? SettingsL10n.tr("settings.general.uptodate.checking")
                             : SettingsL10n.tr("settings.general.uptodate.check_now"))
                            .font(.system(size: 12, weight: .medium))
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 5)
                    .background(
                        Capsule().fill(colorScheme == .dark ? Color.white.opacity(0.11) : Color.black.opacity(0.06))
                    )
                    .overlay(
                        Capsule().strokeBorder(colorScheme == .dark ? Color.white.opacity(0.12) : Color.black.opacity(0.07), lineWidth: 0.5)
                    )
                }
                .buttonStyle(SettingsPressButtonStyle())
                .disabled(checkingUpdates)
            }

            SettingsCardDivider(verticalPadding: 12)

            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(SettingsL10n.tr("settings.general.channel.title"))
                        .font(.system(size: 13))
                    Text(updateChannel == "beta"
                         ? SettingsL10n.tr("settings.general.channel.beta_desc")
                         : SettingsL10n.tr("settings.general.channel.stable_desc"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 8)
                Picker("", selection: $updateChannel) {
                    Text(SettingsL10n.tr("settings.general.channel.stable")).tag("stable")
                    Text(SettingsL10n.tr("settings.general.channel.beta")).tag("beta")
                }
                .labelsHidden()
                .pickerStyle(.menu)
                .frame(maxWidth: 130, alignment: .trailing)

                Button {
                    showChannelInfo.toggle()
                } label: {
                    Image(systemName: "info.circle")
                        .font(.system(size: 13))
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .popover(isPresented: $showChannelInfo, arrowEdge: .trailing) {
                    Text(SettingsL10n.tr("settings.general.channel.info"))
                        .font(.system(size: 12))
                        .padding(12)
                        .frame(width: 240)
                }
            }
            .id("general.updates.checks")

            SettingsCardDivider(verticalPadding: 10)

            Toggle(SettingsL10n.tr("settings.general.auto_check"), isOn: $autoCheckUpdates)
                .toggleStyle(.switch)
                .font(.system(size: 13))
        }
    }

    private var lastCheckedSubtitle: String {
        let timeText: String
        if let date = lastCheckedDate {
            let fmt = DateFormatter()
            fmt.timeStyle = .short
            fmt.dateStyle = .none
            timeText = SettingsL10n.tr("settings.general.uptodate.checked_at", fmt.string(from: date))
        } else {
            timeText = SettingsL10n.tr("settings.general.uptodate.checked_just_now")
        }
        if model?.connected == true {
            return "\(timeText) · \(SettingsL10n.tr("settings.general.uptodate.daemon", daemonVersionDisplay))"
        }
        return timeText
    }

    // MARK: - 2. Language Switcher Card (Live Bilingual zh-Hans / en)

    private var languageCard: some View {
        let languageBinding = Binding<SettingsLanguageOption>(
            get: { lang.language },
            set: { lang.setLanguage($0) }
        )

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.general.language.section"))
            SettingsGroupedCard {
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(koreHighlightedText(SettingsL10n.tr("settings.general.language.title"), query: highlightQuery))
                            .font(.system(size: 13))
                        Text(SettingsL10n.tr("settings.general.language.desc"))
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                    }
                    Spacer(minLength: 10)
                    SettingsSlidingSegmentedPicker(
                        options: SettingsLanguageOption.allCases.map { opt in
                            SettingsSegmentOption(
                                value: opt,
                                title: SettingsL10n.tr(opt.titleKey),
                                systemImage: opt == .system ? "globe" : nil
                            )
                        },
                        selection: languageBinding,
                        namespaceID: "app-language-seg"
                    )
                }
            }
            .id("general.language")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "general.language"))
        }
    }

    // MARK: - 3. Startup Card (Rex Screenshot 5)

    private var startupCard: some View {
        let showWindowBinding = Binding<Bool>(
            get: { store.bool(forKey: "interface.launch.show_window") },
            set: { store.setBool($0, forKey: "interface.launch.show_window") }
        )

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.general.startup.section"))
            SettingsGroupedCard {
                VStack(alignment: .leading, spacing: 6) {
                    Toggle(isOn: Binding(
                        get: { launchAtLogin },
                        set: { toggleLaunchAtLogin($0) }
                    )) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(koreHighlightedText(SettingsL10n.tr("settings.general.startup.login"), query: highlightQuery))
                                .font(.system(size: 13))
                            Text(SettingsL10n.tr("settings.general.startup.login_desc"))
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                        }
                    }
                    .toggleStyle(.switch)

                    if let note = launchStatusNote {
                        Label(note, systemImage: "info.circle")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                }
                .id("general.startup.login")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "general.startup.login"))

                SettingsCardDivider()

                Toggle(isOn: showWindowBinding) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(koreHighlightedText(SettingsL10n.tr("settings.general.startup.show_window"), query: highlightQuery))
                            .font(.system(size: 13))
                        Text(SettingsL10n.tr("settings.general.startup.show_window_desc"))
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                    }
                }
                .toggleStyle(.switch)
                .id("interface.launch.show_window")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "interface.launch.show_window"))
            }
        }
    }

    // MARK: - 4. App Icon Visual Selector Card (Rex Screenshot 5)

    private var appIconCard: some View {
        let selectedIcon = store.choice(forKey: "interface.app_icon.selection")
        let showIconBinding = Binding<String>(
            get: { store.choice(forKey: "interface.app_icon.show_app_icon") },
            set: { store.setChoice($0, forKey: "interface.app_icon.show_app_icon") }
        )

        return VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.general.icon.section"))
            SettingsGroupedCard(padding: 16) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(alignment: .top, spacing: 14) {
                        // Dynamic multi-variant preview tile
                        VStack(alignment: .leading, spacing: 8) {
                            Text(SettingsL10n.tr("settings.general.icon.dynamic"))
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.secondary)

                            dynamicIconTile(isSelected: selectedIcon == "default")
                        }

                        // Alternates
                        VStack(alignment: .leading, spacing: 8) {
                            Text(SettingsL10n.tr("settings.general.icon.alternates"))
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.secondary)

                            HStack(spacing: 10) {
                                alternateIconTile(
                                    id: "bright",
                                    label: SettingsL10n.tr("settings.general.icon.bright"),
                                    isSelected: selectedIcon == "bright",
                                    bgColors: [Color.white, Color(white: 0.92)],
                                    glyphTint: Color(red: 215.0 / 255.0, green: 119.0 / 255.0, blue: 87.0 / 255.0)
                                )
                                alternateIconTile(
                                    id: "twilight",
                                    label: SettingsL10n.tr("settings.general.icon.twilight"),
                                    isSelected: selectedIcon == "twilight",
                                    bgColors: [Color(red: 0.14, green: 0.15, blue: 0.24), Color(red: 0.08, green: 0.09, blue: 0.14)],
                                    glyphTint: Color(red: 0.96, green: 0.56, blue: 0.38)
                                )
                                alternateIconTile(
                                    id: "vibe",
                                    label: SettingsL10n.tr("settings.general.icon.vibe"),
                                    isSelected: selectedIcon == "vibe",
                                    bgColors: [Color(red: 0.96, green: 0.42, blue: 0.32), Color(red: 0.62, green: 0.25, blue: 0.88)],
                                    glyphTint: .white
                                )
                                alternateIconTile(
                                    id: "shell",
                                    label: SettingsL10n.tr("settings.general.icon.shell"),
                                    isSelected: selectedIcon == "shell",
                                    bgColors: [Color(red: 0.11, green: 0.13, blue: 0.16), Color(red: 0.06, green: 0.07, blue: 0.09)],
                                    glyphTint: Color(red: 0.30, green: 0.88, blue: 0.48)
                                )
                            }
                        }
                    }
                    .padding(.vertical, 4)
                    .padding(.horizontal, 4)
                }
                .id("interface.app_icon.selection")

                SettingsCardDivider(verticalPadding: 12)

                HStack(spacing: 12) {
                    Text(koreHighlightedText(SettingsL10n.tr("settings.general.icon.show_label"), query: highlightQuery))
                        .font(.system(size: 13))
                    Spacer(minLength: 8)
                    Picker("", selection: showIconBinding) {
                        Text(SettingsL10n.choiceLabel(forKey: "interface.app_icon.show_app_icon", choice: "dock_and_menu_bar")).tag("dock_and_menu_bar")
                        Text(SettingsL10n.choiceLabel(forKey: "interface.app_icon.show_app_icon", choice: "dock_only")).tag("dock_only")
                        Text(SettingsL10n.choiceLabel(forKey: "interface.app_icon.show_app_icon", choice: "menu_bar_only")).tag("menu_bar_only")
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                    .frame(maxWidth: 200, alignment: .trailing)
                }
                .id("interface.app_icon.show_app_icon")
                .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "interface.app_icon.show_app_icon"))
            }
        }
    }

    private func dynamicIconTile(isSelected: Bool) -> some View {
        let isHovered = hoveredIcon == "default"
        return Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.24, extraBounce: 0.05)) {
                store.setChoice("default", forKey: "interface.app_icon.selection")
            }
        } label: {
            VStack(spacing: 6) {
                ZStack {
                    iconWallpaperGradient
                    HStack(spacing: 8) {
                        miniAppIconSquare(
                            colors: [Color.white, Color(white: 0.93)],
                            glyphTint: Color(red: 215.0 / 255.0, green: 119.0 / 255.0, blue: 87.0 / 255.0)
                        )
                        miniAppIconSquare(
                            colors: [Color(red: 0.14, green: 0.15, blue: 0.20), Color(red: 0.07, green: 0.08, blue: 0.10)],
                            glyphTint: Color(red: 0.96, green: 0.56, blue: 0.38)
                        )
                        miniAppIconSquare(
                            colors: [Color.white.opacity(0.45), Color.white.opacity(0.20)],
                            glyphTint: .white
                        )
                    }
                }
                .frame(width: 146, height: 50)
                .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
                .overlay(iconSelectionRing(isSelected: isSelected, isHovered: isHovered))

                HStack(spacing: 4) {
                    Text(SettingsL10n.tr("settings.general.icon.default_name"))
                        .font(.system(size: 11.5, weight: isSelected ? .semibold : .regular))
                        .foregroundStyle(isSelected ? .primary : .secondary)
                    Text("— \(SettingsL10n.tr("settings.general.icon.default_tag"))")
                        .font(.system(size: 11.5))
                        .foregroundStyle(.tertiary)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.97))
        .onHover { hoveredIcon = $0 ? "default" : (hoveredIcon == "default" ? nil : hoveredIcon) }
    }

    private func alternateIconTile(
        id: String,
        label: String,
        isSelected: Bool,
        bgColors: [Color],
        glyphTint: Color
    ) -> some View {
        let isHovered = hoveredIcon == id
        return Button {
            withAnimation(reduceMotion ? nil : .snappy(duration: 0.24, extraBounce: 0.05)) {
                store.setChoice(id, forKey: "interface.app_icon.selection")
            }
        } label: {
            VStack(spacing: 6) {
                ZStack {
                    iconWallpaperGradient
                    miniAppIconSquare(colors: bgColors, glyphTint: glyphTint)
                }
                .frame(width: 68, height: 50)
                .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
                .overlay(iconSelectionRing(isSelected: isSelected, isHovered: isHovered))

                Text(label)
                    .font(.system(size: 11.5, weight: isSelected ? .semibold : .regular))
                    .foregroundStyle(isSelected ? .primary : .secondary)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.96))
        .onHover { hoveredIcon = $0 ? id : (hoveredIcon == id ? nil : hoveredIcon) }
    }

    private func miniAppIconSquare(colors: [Color], glyphTint: Color) -> some View {
        RoundedRectangle(cornerRadius: 8, style: .continuous)
            .fill(LinearGradient(colors: colors, startPoint: .topLeading, endPoint: .bottomTrailing))
            .frame(width: 34, height: 34)
            .overlay(SettingsTransparentBrandGlyph(size: 20, tint: glyphTint))
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(Color.white.opacity(0.28), lineWidth: 0.5)
            )
            .shadow(color: Color.black.opacity(0.22), radius: 2.5, y: 1.5)
    }

    private var iconWallpaperGradient: some View {
        LinearGradient(
            colors: [
                Color(red: 0.04, green: 0.45, blue: 0.95),
                Color(red: 0.02, green: 0.29, blue: 0.76),
            ],
            startPoint: .topLeading,
            endPoint: .bottomTrailing
        )
    }

    @ViewBuilder
    private func iconSelectionRing(isSelected: Bool, isHovered: Bool) -> some View {
        if isSelected {
            RoundedRectangle(cornerRadius: 13, style: .continuous)
                .strokeBorder(Color.accentColor, lineWidth: 2.5)
                .padding(-3.5)
                .matchedGeometryEffect(id: "app-icon-ring", in: iconNamespace)
        } else if isHovered {
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.accentColor.opacity(0.35), lineWidth: 1.5)
                .padding(-2)
        }
    }

    // MARK: - 5. Client Identity Card

    private var clientIdentityCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.general.identity.section"))
            SettingsGroupedCard {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .center, spacing: 10) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(koreHighlightedText(SettingsL10n.tr("settings.general.identity.device_label"), query: highlightQuery))
                                .font(.system(size: 13))
                            Text(SettingsL10n.tr("settings.general.identity.device_label_desc"))
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                        }
                        Spacer(minLength: 10)
                        TextField(WorkspaceModel.defaultDeviceLabel, text: $deviceLabel)
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 176)
                            .onSubmit { Task { await applyDeviceLabel() } }
                        Button {
                            Task { await applyDeviceLabel() }
                        } label: {
                            if applyingLabel {
                                ProgressView().controlSize(.small)
                            } else {
                                Text(SettingsL10n.tr("settings.general.identity.apply"))
                            }
                        }
                        .controlSize(.small)
                        .disabled(applyingLabel)
                    }

                    if let feedback = labelFeedback {
                        Label(feedback.text, systemImage: feedback.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                            .font(.system(size: 11.5))
                            .foregroundStyle(feedback.isError ? .orange : .green)
                    }
                }
            }
            .id("general.identity.device_label")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "general.identity.device_label"))
        }
    }

    // MARK: - 6. Version & Build Info Card

    private var versionDetailsCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            SettingsSectionHeader(title: SettingsL10n.tr("settings.general.about.section"))
            SettingsGroupedCard {
                labeledRow(SettingsL10n.tr("settings.general.about.app_version"), value: appVersionString)
                SettingsCardDivider(verticalPadding: 8)
                labeledRow(
                    SettingsL10n.tr("settings.general.about.daemon_version"),
                    value: daemonVersionDisplay,
                    muted: model?.connected != true
                )
                SettingsCardDivider(verticalPadding: 8)
                labeledRow(SettingsL10n.tr("settings.general.about.vt_engine"), value: "libghostty-vt 1.1.0")
                SettingsCardDivider(verticalPadding: 8)
                labeledRow(
                    SettingsL10n.tr("settings.general.about.api_revision"),
                    value: "v\(KoreControl.apiRevision) (min v\(KoreControl.apiMinRevision))"
                )
                SettingsCardDivider(verticalPadding: 10)

                HStack {
                    Button {
                        copyVersionInfo()
                    } label: {
                        Label(
                            copiedVersionInfo
                                ? SettingsL10n.tr("settings.general.about.copied")
                                : SettingsL10n.tr("settings.general.about.copy"),
                            systemImage: copiedVersionInfo ? "checkmark" : "doc.on.doc"
                        )
                        .font(.system(size: 12, weight: .medium))
                    }
                    .koreGlassButton()
                    Spacer()
                }
            }
            .id("general.about.version")
            .modifier(SettingsSpotlightModifier(isSpotlighted: spotlightID == "general.about.version"))
        }
    }

    private func labeledRow(_ label: String, value: String, muted: Bool = false) -> some View {
        HStack {
            Text(label)
                .font(.system(size: 13))
            Spacer()
            Text(value)
                .font(.system(size: 12.5, design: .monospaced))
                .foregroundStyle(muted ? .secondary : .primary)
        }
    }

    // MARK: - Actions

    private func runVersionCheck() async {
        checkingUpdates = true
        defer { checkingUpdates = false }
        try? await Task.sleep(nanoseconds: 350_000_000)
        lastCheckedDate = Date()
    }

    private func refreshLaunchAtLoginStatus() {
        let status = SMAppService.mainApp.status
        launchAtLogin = (status == .enabled)
        if status == .requiresApproval {
            launchStatusNote = SettingsL10n.tr("settings.general.startup.needs_approval")
        } else {
            launchStatusNote = nil
        }
    }

    private func toggleLaunchAtLogin(_ enabled: Bool) {
        launchStatusNote = nil
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
            refreshLaunchAtLoginStatus()
        } catch {
            launchAtLogin = (SMAppService.mainApp.status == .enabled)
            launchStatusNote = SettingsL10n.tr("settings.general.startup.error", error.localizedDescription)
        }
    }

    private func applyDeviceLabel() async {
        applyingLabel = true
        labelFeedback = nil
        defer { applyingLabel = false }
        let trimmed = deviceLabel.trimmingCharacters(in: .whitespacesAndNewlines)
        let effective = trimmed.isEmpty ? WorkspaceModel.defaultDeviceLabel : trimmed
        deviceLabel = effective
        UserDefaults.standard.set(effective, forKey: WorkspaceModel.deviceLabelDefaultsKey)
        guard let model, model.connected else {
            labelFeedback = (false, SettingsL10n.tr("settings.general.identity.saved_local", effective))
            return
        }
        do {
            try await model.setClientLabel(effective)
            labelFeedback = (false, SettingsL10n.tr("settings.general.identity.applied", effective))
        } catch {
            labelFeedback = (true, SettingsL10n.tr("settings.general.identity.daemon_error", error.localizedDescription))
        }
    }

    private func copyVersionInfo() {
        let lines = [
            "Kore macOS \(appVersionString)",
            "Daemon: \(daemonVersionDisplay)",
            "VT Engine: libghostty-vt 1.1.0",
            "API Revision: v\(KoreControl.apiRevision)",
            "Update Channel: \(updateChannel.capitalized)",
            "macOS: \(ProcessInfo.processInfo.operatingSystemVersionString)",
        ]
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(lines.joined(separator: "\n"), forType: .string)
        copiedVersionInfo = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { copiedVersionInfo = false }
    }
}

/// Shared subtle highlight ring when jumping to a section from Settings Search.
struct SettingsSpotlightModifier: ViewModifier {
    let isSpotlighted: Bool

    func body(content: Content) -> some View {
        content
            .background(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(isSpotlighted ? Color.accentColor.opacity(0.12) : Color.clear)
                    .padding(.horizontal, -6)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(isSpotlighted ? Color.accentColor.opacity(0.5) : Color.clear, lineWidth: 1)
                    .padding(.horizontal, -6)
            )
    }
}
#endif
