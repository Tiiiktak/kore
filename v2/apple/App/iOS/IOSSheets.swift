#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Detached "Connect to Remote Host" bottom sheet matching rex-ios-ui-spec §2.6 / S1.
struct IOSConnectHostSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.dismiss) private var dismiss
    @State private var showManualSetup = false
    @State private var showQRPlaceholder = false
    @State private var keychainError: String?

    var body: some View {
        NavigationStack {
            if showManualSetup {
                manualSetupForm
            } else {
                landingSheet
            }
        }
        .presentationDetents(showManualSetup ? [.medium, .large] : [.height(290), .medium])
        .presentationDragIndicator(.hidden)
        .presentationCornerRadius(38)
        .onAppear {
            if model.address.isEmpty, let saved = IOSConnectionKeychain.load() {
                model.address = saved.url
                model.token = saved.token
            }
        }
    }

    private var landingSheet: some View {
        VStack(spacing: 0) {
            Text("Connect to Remote Host")
                .font(.system(size: 20, weight: .bold))
                .multilineTextAlignment(.center)
                .padding(.top, 24)

            Text("Enter your Kore server's address or scan its pairing code.")
                .font(.system(size: 15, weight: .regular))
                .foregroundStyle(Color(koreHex: KorePalette.textSecondaryLight))
                .multilineTextAlignment(.center)
                .padding(.top, 8)
                .padding(.horizontal, 12)

            VStack(spacing: 12) {
                Button {
                    withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                        showManualSetup = true
                    }
                } label: {
                    Text("Set Up Manually")
                        .font(.system(size: 17, weight: .semibold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 52)
                }
                .koreGlassButton()
                .buttonBorderShape(.capsule)

                Button {
                    showQRPlaceholder = true
                } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "qrcode")
                            .font(.system(size: 18, weight: .semibold))
                        Text("Pair via QR Code")
                            .font(.system(size: 17, weight: .semibold))
                    }
                    .frame(maxWidth: .infinity)
                    .frame(height: 52)
                }
                .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
                .buttonBorderShape(.capsule)
            }
            .padding(.top, 22)

            Spacer(minLength: 0)
        }
        .padding(.horizontal, 20)
        .padding(.bottom, 20)
        .alert("QR Pairing", isPresented: $showQRPlaceholder) {
            Button("Set Up Manually") { showManualSetup = true }
            Button("OK", role: .cancel) {}
        } message: {
            Text("Scan pairing requires the kore://pair handshake on the server. Use Set Up Manually to connect by URL.")
        }
    }

    private var manualSetupForm: some View {
        Form {
            Section("Server") {
                TextField("http://host:port", text: $model.address)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                SecureField("Bearer Token (optional)", text: $model.token)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
            }
            if let error = model.error {
                Section {
                    Text(error)
                        .font(.footnote)
                        .foregroundStyle(.red)
                }
            }
            if let keychainError {
                Section {
                    Label(keychainError, systemImage: "exclamationmark.triangle.fill")
                        .font(.footnote)
                        .foregroundStyle(.orange)
                }
            }
            Section {
                Button {
                    Task {
                        keychainError = nil
                        IOSAppLifecycleCoordinator.shared.markUserConnecting()
                        await model.connect()
                        if model.connected && model.error == nil {
                            do {
                                try IOSConnectionKeychain.save(url: model.address, token: model.token)
                                dismiss()
                            } catch {
                                keychainError = error.localizedDescription
                            }
                        }
                    }
                } label: {
                    HStack {
                        Spacer()
                        if model.busy {
                            ProgressView()
                        } else {
                            Text("Connect")
                                .font(.system(size: 17, weight: .semibold))
                        }
                        Spacer()
                    }
                }
                .disabled(model.busy || model.address.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)

                if model.connected {
                    Button("Disconnect", role: .destructive) {
                        IOSConnectionKeychain.clear()
                        IOSAppLifecycleCoordinator.shared.markUserDisconnected()
                        model.disconnect()
                        dismiss()
                    }
                }
            }
        }
        .alert("Couldn't Save Credentials", isPresented: Binding(
            get: { keychainError != nil },
            set: { if !$0 { keychainError = nil } }
        )) {
            Button("Continue Anyway") {
                keychainError = nil
                dismiss()
            }
            Button("OK", role: .cancel) {}
        } message: {
            Text(keychainError ?? "Unable to store credentials in the Keychain.")
        }
        .navigationTitle("Set Up Manually")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("Back") { showManualSetup = false }
            }
            ToolbarItem(placement: .topBarTrailing) {
                Button("Close") { dismiss() }
            }
        }
    }
}

/// Settings modal sheet matching rex-ios-ui-spec §2.7 / S4.
struct IOSSettingsSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var preferences = IOSPreferences.shared
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var colorScheme
    let onRequestConnect: () -> Void

    @State private var searchText = ""

    private struct SettingsItem: Identifiable {
        let id: String
        let title: String
        let icon: String
        let iconColors: [Color]
        let iconForeground: Color
        let trailingText: String?
        let countBadge: String?
        let section: Int
    }

    private var optionAsAltLabel: String {
        switch preferences.optionAsAlt {
        case .automatic: return "Auto"
        case .both, .left, .right: return "Alt"
        case .none: return "Off"
        }
    }

    private var items: [SettingsItem] {
        let hostCount = model.host == nil ? "0" : "1"
        let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "1.0.0"
        return [
            SettingsItem(id: "hosts", title: "Remote Hosts", icon: "globe", iconColors: [Color(koreHex: 0xAF52DE)], iconForeground: .white, trailingText: nil, countBadge: hostCount, section: 1),
            SettingsItem(id: "interface", title: "Interface", icon: "switch.2", iconColors: [Color(koreHex: 0xE5E5EA)], iconForeground: Color(koreHex: KorePalette.accent), trailingText: preferences.appearance.rawValue, countBadge: nil, section: 2),
            SettingsItem(id: "terminal", title: "Terminal", icon: "terminal.fill", iconColors: [Color(koreHex: 0x1C1C1E)], iconForeground: Color(koreHex: 0x34C759), trailingText: "\(Int(preferences.baseFontSize)) pt", countBadge: nil, section: 3),
            SettingsItem(id: "keyboard", title: "Keyboard", icon: "keyboard", iconColors: [Color(koreHex: 0xE5E5EA)], iconForeground: Color(koreHex: 0x636366), trailingText: optionAsAltLabel, countBadge: nil, section: 3),
            SettingsItem(id: "developer", title: "Developer", icon: "hammer.fill", iconColors: [Color(koreHex: 0x8E9BAE)], iconForeground: .white, trailingText: nil, countBadge: nil, section: 4),
            SettingsItem(id: "about", title: "About", icon: "sparkles", iconColors: [Color(koreHex: 0xFF2D55), Color(koreHex: 0xAF52DE), Color(koreHex: 0xFF9500)], iconForeground: .white, trailingText: version, countBadge: nil, section: 5),
        ]
    }

    private var filteredSections: [[SettingsItem]] {
        let q = searchText.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let filtered = q.isEmpty ? items : items.filter { $0.title.lowercased().contains(q) }
        return (1...5).compactMap { section in
            let rows = filtered.filter { $0.section == section }
            return rows.isEmpty ? nil : rows
        }
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 20) {
                    ForEach(Array(filteredSections.enumerated()), id: \.offset) { _, sectionRows in
                        VStack(spacing: 0) {
                            ForEach(Array(sectionRows.enumerated()), id: \.element.id) { index, item in
                                settingsRow(item)
                                if index < sectionRows.count - 1 {
                                    Rectangle()
                                        .fill(colorScheme == .dark ? Color.white.opacity(0.10) : Color(koreHex: KorePalette.hairlineLight))
                                        .frame(height: 0.5)
                                        .padding(.leading, 56)
                                }
                            }
                        }
                        .background(
                            colorScheme == .dark ? Color(koreHex: KorePalette.cardDark) : Color(koreHex: KorePalette.cardLight),
                            in: RoundedRectangle(cornerRadius: 22, style: .continuous)
                        )
                    }
                }
                .padding(.horizontal, 16)
                .padding(.top, 12)
                .padding(.bottom, 20)
            }
            .background(
                (colorScheme == .dark ? Color(koreHex: KorePalette.groupedCanvasDark) : Color(koreHex: KorePalette.groupedCanvasLight))
                    .ignoresSafeArea()
            )
            .koreScrollEdgeSoft(.bottom)
            .koreSafeAreaBar(edge: .bottom) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 17))
                        .foregroundStyle(colorScheme == .dark ? .white : Color(koreHex: KorePalette.textPrimaryLight))
                    TextField("Search Settings", text: $searchText)
                        .font(.system(size: 16))
                }
                .padding(.horizontal, 16)
                .frame(height: 44)
                .koreGlassSurface(.interactive(), in: .capsule)
                .padding(.horizontal, 16)
                .padding(.bottom, 14)
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button { dismiss() } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 15, weight: .semibold))
                    }
                    .accessibilityLabel("Close Settings")
                }
            }
        }
        .presentationCornerRadius(38)
    }

    @ViewBuilder
    private func settingsRow(_ item: SettingsItem) -> some View {
        if item.id == "hosts" {
            Button {
                onRequestConnect()
            } label: {
                rowContent(item)
            }
            .buttonStyle(.plain)
        } else {
            NavigationLink {
                settingsDetail(item)
            } label: {
                rowContent(item)
            }
            .buttonStyle(.plain)
        }
    }

    private func rowContent(_ item: SettingsItem) -> some View {
        HStack(spacing: 12) {
            ZStack {
                if item.iconColors.count > 1 {
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(LinearGradient(colors: item.iconColors, startPoint: .topLeading, endPoint: .bottomTrailing))
                } else {
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(item.iconColors.first ?? .gray)
                }
                Image(systemName: item.icon)
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(item.iconForeground)
            }
            .frame(width: 28, height: 28)

            Text(item.title)
                .font(.system(size: 16, weight: .regular))
                .foregroundStyle(colorScheme == .dark ? .white : Color(koreHex: KorePalette.textPrimaryLight))

            Spacer()

            if let count = item.countBadge {
                Text(count)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(Color(koreHex: KorePalette.textSecondaryLight))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(Color(koreHex: 0xE5E5EA), in: Capsule())
            }

            if let trailing = item.trailingText {
                Text(trailing)
                    .font(.system(size: 16))
                    .foregroundStyle(Color(koreHex: KorePalette.textTertiary))
            }

            Image(systemName: "chevron.right")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(Color(koreHex: 0xC7C7CC))
        }
        .padding(.horizontal, 14)
        .frame(height: 52)
        .contentShape(Rectangle())
    }

    @ViewBuilder
    private func settingsDetail(_ item: SettingsItem) -> some View {
        List {
            switch item.id {
            case "interface":
                Section("Appearance") {
                    Picker("Color Scheme", selection: $preferences.appearance) {
                        ForEach(IOSPreferences.Appearance.allCases) { mode in
                            Text(mode.rawValue).tag(mode)
                        }
                    }
                    .pickerStyle(.inline)
                }
                Section {
                    Text("Terminal panes always keep a dark canvas while sidebars, lists, and sheets follow your chosen appearance.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }

            case "terminal":
                Section("Typography") {
                    Stepper(value: $preferences.baseFontSize, in: 8...32, step: 1) {
                        LabeledContent("Font Size", value: "\(Int(preferences.baseFontSize)) pt")
                    }
                    Button("Reset to Default (13 pt)") {
                        preferences.baseFontSize = 13
                    }
                    .disabled(preferences.baseFontSize == 13)
                }

            case "keyboard":
                Section("Hardware Keyboard") {
                    Picker("Option Key as Alt", selection: $preferences.optionAsAlt) {
                        Text("Automatic").tag(KoreOptionAsAlt.automatic)
                        Text("Treat Option as Alt").tag(KoreOptionAsAlt.both)
                        Text("Compose Characters (Off)").tag(KoreOptionAsAlt.none)
                    }
                    .pickerStyle(.inline)
                }
                Section {
                    Text("Shell word-navigation shortcuts (Option+Left/Right, Cmd+Left/Right, Cmd+Backspace) work via Rex's keymap regardless of this setting.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }

            case "developer":
                Section("Connection Diagnostics") {
                    LabeledContent("Connected", value: model.connected ? "Yes" : "No")
                    LabeledContent("Host", value: IOSBlockPresentation.hostDisplayName(model.host))
                    LabeledContent("Blocks", value: "\(model.blocks.count)")
                    if let rtt = model.terminalRTTms {
                        LabeledContent("RTT", value: "\(rtt) ms")
                    }
                }
                Section("Recovery") {
                    Button("Reconnect Terminal Stream") {
                        model.reconnectTerminal()
                        Task { await model.refresh() }
                    }
                    .disabled(!model.connected)

                    Button("Clear Saved Host Credentials", role: .destructive) {
                        IOSConnectionKeychain.clear()
                    }
                }

            default:
                Section("Kore for iOS & iPadOS") {
                    let short = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "1.0.0"
                    let build = Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "1"
                    LabeledContent("Version", value: "\(short) (\(build))")
                    Button("Copy Version") {
                        UIPasteboard.general.string = "Kore \(short) (\(build))"
                    }
                }
            }
        }
        .navigationTitle(item.title)
        .navigationBarTitleDisplayMode(.inline)
    }
}
#endif
