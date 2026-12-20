#if os(iOS)
import SwiftUI
import KoreDesign
import KoreProtocol
import KoreTerminalCore
#if canImport(VisionKit)
import VisionKit
#endif

/// "Connect to Remote Host" sheet (rex-ios-ui-spec §2.6 / S1): saved hosts
/// from `KoreHostStore`, then Add Host and Pair. One sheet with pushed
/// steps, a medium detent first, and Close always available
/// (apple-design: sheets.md, modality.md).
struct IOSConnectHostSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var hosts = IOSHostStore.shared
    @Environment(\.dismiss) private var dismiss

    enum Step: Hashable {
        case editHost(String?)
        case pair
    }

    @State private var path: [Step] = []
    @State private var connectingHostID: String?

    var body: some View {
        NavigationStack(path: $path) {
            landing
                .navigationDestination(for: Step.self) { step in
                    switch step {
                    case .editHost(let id):
                        IOSHostEditorForm(hostID: id, onConnected: { dismiss() })
                    case .pair:
                        IOSPairHostForm(onPaired: { dismiss() })
                    }
                }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .presentationCornerRadius(38)
        .onAppear { hosts.reload() }
    }

    private var landing: some View {
        List {
            if !hosts.hosts.isEmpty {
                Section("Saved Hosts") {
                    ForEach(hosts.hosts) { host in
                        hostRow(host)
                    }
                }
            }
            Section {
                Button {
                    path.append(.pair)
                } label: {
                    Label("Pair with Code or Link", systemImage: "qrcode")
                }
                Button {
                    path.append(.editHost(nil))
                } label: {
                    Label("Add Host Manually", systemImage: "plus")
                }
            } footer: {
                Text("Run `kore pair` on the host to get a kore://pair link and a code.")
            }
            if model.connected {
                Section {
                    Button("Disconnect", role: .destructive) {
                        IOSAppLifecycleCoordinator.shared.markUserDisconnected()
                        hosts.didDisconnect()
                        model.disconnect()
                        dismiss()
                    }
                }
            }
            if let error = model.error {
                Section {
                    Label(error, systemImage: "exclamationmark.triangle.fill")
                        .font(.footnote)
                        .foregroundStyle(.red)
                }
            }
        }
        .navigationTitle("Connect to Remote Host")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button("Close") { dismiss() }
            }
        }
    }

    private func hostRow(_ host: KoreHostProfile) -> some View {
        let isActive = model.connected && hosts.activeHostID == host.id
        return Button {
            guard !model.busy else { return }
            connectingHostID = host.id
            Task {
                IOSAppLifecycleCoordinator.shared.markUserConnecting()
                await hosts.connect(model, to: host)
                connectingHostID = nil
                if model.connected { dismiss() }
            }
        } label: {
            HStack(spacing: 12) {
                Image(systemName: host.tlsFingerprint != nil ? "lock.shield" : "server.rack")
                    .foregroundStyle(.secondary)
                    .frame(width: 24)
                VStack(alignment: .leading, spacing: 2) {
                    Text(host.label)
                        .foregroundStyle(.primary)
                    Text(host.primaryEndpoint ?? "")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Spacer()
                if connectingHostID == host.id {
                    ProgressView()
                } else if isActive {
                    Image(systemName: "checkmark")
                        .foregroundStyle(Color.accentColor)
                        .accessibilityLabel("Connected")
                }
            }
        }
        .swipeActions {
            Button("Delete", role: .destructive) {
                try? hosts.remove(id: host.id)
            }
            Button("Edit") { path.append(.editHost(host.id)) }
                .tint(.gray)
        }
        .contextMenu {
            Button { path.append(.editHost(host.id)) } label: { Label("Edit Host", systemImage: "pencil") }
            Button(role: .destructive) { try? hosts.remove(id: host.id) } label: { Label("Delete Host", systemImage: "trash") }
        }
    }
}

/// Add or edit one `KoreHostProfile`: label, endpoint (`KoreEndpointSpec`),
/// TLS pin (`KoreTLSPin`) and token (kept in the Keychain).
struct IOSHostEditorForm: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var hosts = IOSHostStore.shared
    @Environment(\.dismiss) private var dismiss

    let hostID: String?
    let onConnected: () -> Void

    @State private var label = ""
    @State private var endpoint = ""
    @State private var fingerprint = ""
    @State private var token = ""
    @State private var tokenEdited = false
    @State private var formError: String?
    @State private var working = false
    @State private var showQRScanner = false
    @State private var loaded = false

    private var isEditing: Bool { hostID != nil }

    /// Validates as the person types, with the same parser the store uses.
    private var endpointIssue: String? {
        let raw = endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty else { return nil }
        do {
            let spec = try KoreEndpointSpec.parseOrHostPort(raw)
            switch spec {
            case .http, .relay: return nil
            default: return IOSHostStore.HostError.unsupportedTransport(spec.transportKind.rawValue).localizedDescription
            }
        } catch {
            return error.localizedDescription
        }
    }

    private var fingerprintIssue: String? {
        let raw = fingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty else { return nil }
        do { _ = try KoreTLSPin(parsing: raw); return nil } catch { return error.localizedDescription }
    }

    private var canSave: Bool {
        !label.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !endpoint.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && endpointIssue == nil && fingerprintIssue == nil && !working
    }

    var body: some View {
        Form {
            Section("Host") {
                TextField("Name", text: $label)
                    .textContentType(.name)
                TextField("https://host:8198 or relay://relay.host/id", text: $endpoint)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                if let endpointIssue {
                    Text(endpointIssue).font(.footnote).foregroundStyle(.red)
                }
            }
            Section {
                TextField("sha256:… or spki-sha256:…", text: $fingerprint)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .font(.system(.body, design: .monospaced))
                if let fingerprintIssue {
                    Text(fingerprintIssue).font(.footnote).foregroundStyle(.red)
                }
            } header: {
                Text("Certificate Pin")
            } footer: {
                Text("For an https host with a self-signed certificate. Kore refuses the connection when the server's certificate doesn't match.")
            }
            Section {
                SecureField(isEditing ? "Unchanged" : "Bearer Token", text: $token)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .onChange(of: token) { _, _ in tokenEdited = true }
            } header: {
                Text("Token")
            } footer: {
                Text("Stored in the Keychain on this device only.")
            }
            if let formError {
                Section {
                    Label(formError, systemImage: "exclamationmark.triangle.fill")
                        .font(.footnote)
                        .foregroundStyle(.red)
                }
            }
            Section {
                Button {
                    Task { await saveAndConnect() }
                } label: {
                    HStack {
                        Spacer()
                        if working { ProgressView() } else { Text("Save and Connect").fontWeight(.semibold) }
                        Spacer()
                    }
                }
                .disabled(!canSave)
                if isEditing {
                    Button("Delete Host", role: .destructive) {
                        if let hostID { try? hosts.remove(id: hostID) }
                        dismiss()
                    }
                }
            }
        }
        .navigationTitle(isEditing ? "Edit Host" : "Add Host")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Save") { save(connect: false) }
                    .disabled(!canSave)
            }
        }
        .onAppear(perform: load)
    }

    private func load() {
        guard !loaded else { return }
        loaded = true
        guard let hostID, let host = hosts.store.host(id: hostID) else { return }
        label = host.label
        endpoint = host.primaryEndpoint ?? ""
        fingerprint = host.tlsFingerprint ?? ""
        tokenEdited = false
    }

    @discardableResult
    private func save(connect: Bool) -> KoreHostProfile? {
        formError = nil
        do {
            // Editing keeps the saved token unless a new one was typed.
            let newToken: String? = (isEditing && !tokenEdited) ? nil : token
            let saved = try hosts.save(id: hostID, label: label, endpoint: endpoint.trimmingCharacters(in: .whitespacesAndNewlines),
                                       fingerprint: fingerprint, token: newToken)
            if !connect { dismiss() }
            return saved
        } catch {
            formError = error.localizedDescription
            return nil
        }
    }

    private func saveAndConnect() async {
        guard let saved = save(connect: true) else { return }
        working = true
        IOSAppLifecycleCoordinator.shared.markUserConnecting()
        await hosts.connect(model, to: saved)
        working = false
        if model.connected { onConnected() } else { formError = model.error }
    }
}

/// Pair with a host: paste its `kore://pair?…` link, or type the pairing
/// code with the host's address. `KorePairingClient` claims a scoped token;
/// the host is then saved in `KoreHostStore` and connected.
struct IOSPairHostForm: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var hosts = IOSHostStore.shared

    let onPaired: () -> Void

    @State private var input = ""
    @State private var address = ""
    @State private var fingerprint = ""
    @State private var label = ""
    @State private var formError: String?
    @State private var working = false
    @State private var showQRScanner = false

    private var isLink: Bool { input.trimmingCharacters(in: .whitespaces).lowercased().hasPrefix("kore://") }

    /// What the parser reads from a pasted link, shown before claiming.
    private var parsedLink: KorePairingURI? {
        isLink ? try? KorePairingURI(parsing: input) : nil
    }

    private var canPair: Bool {
        let trimmed = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !working else { return false }
        return isLink ? parsedLink != nil : !address.trimmingCharacters(in: .whitespaces).isEmpty
    }

    var body: some View {
        Form {
            Section {
                TextField("kore://pair?… or pairing code", text: $input, axis: .vertical)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .lineLimit(1...4)
                Button {
                    showQRScanner = true
                } label: {
                    Label("Scan QR Code", systemImage: "qrcode.viewfinder")
                }
                if let text = UIPasteboard.general.hasStrings ? "Paste" : nil {
                    Button(text) {
                        if let pasted = UIPasteboard.general.string { input = pasted }
                    }
                }
            } header: {
                Text("Pairing Link or Code")
            } footer: {
                Text("Scan the QR code or paste the link from `kore pair`. The code is single use and expires.")
            }
            if let link = parsedLink {
                Section("From the Link") {
                    LabeledContent("Host", value: link.name ?? link.host ?? "—")
                    LabeledContent("Addresses", value: link.addrs.joined(separator: "\n"))
                    LabeledContent("Certificate Pin", value: link.fp == nil ? "None" : "Pinned")
                }
            } else if !isLink && !input.isEmpty {
                Section("Host") {
                    TextField("https://host:8198", text: $address)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("Certificate pin (optional)", text: $fingerprint)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .font(.system(.body, design: .monospaced))
                }
            } else if isLink {
                Section {
                    Text("This link isn't a valid kore://pair link.").font(.footnote).foregroundStyle(.red)
                }
            }
            Section("Name") {
                TextField("Optional", text: $label)
            }
            if let formError {
                Section {
                    Label(formError, systemImage: "exclamationmark.triangle.fill")
                        .font(.footnote)
                        .foregroundStyle(.red)
                }
            }
            Section {
                Button {
                    Task { await pair() }
                } label: {
                    HStack {
                        Spacer()
                        if working { ProgressView() } else { Text("Pair and Connect").fontWeight(.semibold) }
                        Spacer()
                    }
                }
                .disabled(!canPair)
            }
        }
        .navigationTitle("Pair with Host")
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: $showQRScanner) {
            IOSQRCodeScannerSheet { scanned in
                input = scanned
                showQRScanner = false
            }
        }
    }

    private func pair() async {
        formError = nil
        working = true
        defer { working = false }
        do {
            let host = try await hosts.pair(input: input, address: address, fingerprint: fingerprint, label: label)
            IOSAppLifecycleCoordinator.shared.markUserConnecting()
            await hosts.connect(model, to: host)
            if model.connected { onPaired() } else { formError = model.error }
        } catch {
            formError = error.localizedDescription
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
        let hostCount = "\(IOSHostStore.shared.hosts.count)"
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
                Section("Surface Style") {
                    Picker("Window & Control Style", selection: $preferences.appearanceStyle) {
                        Text("Liquid Glass").tag(KoreAppearanceStyle.glass)
                        Text("Classic").tag(KoreAppearanceStyle.classic)
                    }
                    .pickerStyle(.inline)
                }
                Section {
                    Text("Terminal panes always keep a dark canvas while sidebars, lists, and sheets follow your chosen appearance and surface style.")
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
                    LabeledContent("Sessions", value: "\(model.sessions.count)")
                    LabeledContent("Panes", value: "\(model.allPaneIDs.count)")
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

                    Button("Forget All Saved Hosts", role: .destructive) {
                        IOSHostStore.shared.removeAll()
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

/// Interactive sheet presented when an unpinned HTTPS host presents a self-signed or
/// untrusted TLS certificate on iOS/iPadOS, wired to `model.trustPrompt`.
struct IOSTrustPromptSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.dismiss) private var dismiss
    let prompt: KoreTrustPrompt
    @State private var copied = false

    var body: some View {
        NavigationStack {
            List {
                Section {
                    HStack(alignment: .top, spacing: 14) {
                        Image(systemName: "lock.trianglebadge.exclamationmark")
                            .font(.system(size: 32))
                            .foregroundStyle(.orange)
                        VStack(alignment: .leading, spacing: 4) {
                            Text("Trust “\(prompt.hostName)”?")
                                .font(.headline)
                            Text(prompt.detailDescription)
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.vertical, 4)
                }

                Section(prompt.algorithmLabel) {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(prompt.displayLines, id: \.self) { line in
                            Text(line)
                                .font(.system(.footnote, design: .monospaced))
                                .textSelection(.enabled)
                        }
                    }
                    .padding(.vertical, 2)

                    Button {
                        UIPasteboard.general.string = prompt.copyableFingerprint
                        copied = true
                    } label: {
                        Label(copied ? "Fingerprint Copied" : "Copy Fingerprint", systemImage: copied ? "checkmark" : "doc.on.doc")
                    }
                }

                Section {
                    Button {
                        let accepted = prompt
                        dismiss()
                        Task { await model.trust(accepted) }
                    } label: {
                        HStack {
                            Spacer()
                            Text("Trust and Connect")
                                .fontWeight(.semibold)
                            Spacer()
                        }
                    }
                    .tint(.accentColor)
                }
            }
            .navigationTitle("Untrusted Certificate")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") {
                        model.trustPrompt = nil
                        dismiss()
                    }
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationCornerRadius(38)
    }
}

/// Camera QR scanner using VisionKit `DataScannerViewController` with a graceful fallback
/// on Simulator or devices without camera scanning capability.
struct IOSQRCodeScannerSheet: View {
    @Environment(\.dismiss) private var dismiss
    let onScan: (String) -> Void

    private var scannerAvailable: Bool {
        #if canImport(VisionKit)
        return DataScannerViewController.isSupported && DataScannerViewController.isAvailable
        #else
        return false
        #endif
    }

    var body: some View {
        NavigationStack {
            Group {
                if scannerAvailable {
                    #if canImport(VisionKit)
                    IOSVisionKitQRScannerRepresentable(onScan: onScan)
                        .ignoresSafeArea(edges: .bottom)
                        .overlay(alignment: .bottom) {
                            Text("Point the camera at the QR code from `kore pair`")
                                .font(.footnote.weight(.medium))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 14)
                                .padding(.vertical, 8)
                                .koreGlassSurface(.regular, in: .capsule)
                                .padding(.bottom, 28)
                        }
                    #endif
                } else {
                    ContentUnavailableView {
                        Label("Camera Scanner Unavailable", systemImage: "qrcode.viewfinder")
                    } description: {
                        Text("Camera QR scanning isn't available on this device or simulator. Copy the `kore://pair` link from your server and paste it instead.")
                    } actions: {
                        if let pasted = UIPasteboard.general.string, !pasted.isEmpty {
                            Button("Paste from Clipboard") {
                                onScan(pasted)
                            }
                            .buttonStyle(.borderedProminent)
                        }
                    }
                }
            }
            .navigationTitle("Scan Pairing QR Code")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
        }
    }
}

#if canImport(VisionKit)
private struct IOSVisionKitQRScannerRepresentable: UIViewControllerRepresentable {
    let onScan: (String) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(onScan: onScan)
    }

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let controller = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])],
            qualityLevel: .balanced,
            recognizesMultipleItems: false,
            isHighFrameRateTrackingEnabled: false,
            isPinchToZoomEnabled: true,
            isGuidanceEnabled: true,
            isHighlightingEnabled: true
        )
        controller.delegate = context.coordinator
        try? controller.startScanning()
        return controller
    }

    func updateUIViewController(_ uiViewController: DataScannerViewController, context: Context) {}

    static func dismantleUIViewController(_ uiViewController: DataScannerViewController, coordinator: Coordinator) {
        uiViewController.stopScanning()
    }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        let onScan: (String) -> Void
        private var delivered = false

        init(onScan: @escaping (String) -> Void) {
            self.onScan = onScan
        }

        func dataScanner(_ dataScanner: DataScannerViewController, didAdd addedItems: [RecognizedItem], allItems: [RecognizedItem]) {
            deliverFirstPayload(from: addedItems, scanner: dataScanner)
        }

        func dataScanner(_ dataScanner: DataScannerViewController, didTapOn item: RecognizedItem) {
            deliverFirstPayload(from: [item], scanner: dataScanner)
        }

        private func deliverFirstPayload(from items: [RecognizedItem], scanner: DataScannerViewController) {
            guard !delivered else { return }
            for item in items {
                if case .barcode(let barcode) = item,
                   let payload = barcode.payloadStringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
                   !payload.isEmpty {
                    delivered = true
                    scanner.stopScanning()
                    DispatchQueue.main.async { self.onScan(payload) }
                    return
                }
            }
        }
    }
}
#endif
#endif
