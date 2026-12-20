#if os(macOS)
import SwiftUI
import AppKit
import KoreDesign
import KoreProtocol

/// The Add/Edit Remote Host sheet the shell presents.
struct HostSheetRequest: Identifiable {
    let id = UUID()
    var draft: KoreHostDraft
}

extension ShellState {
    /// Add Remote Host, with `address` typed in already.
    func addHost(address: String = "") {
        hostSheet = HostSheetRequest(draft: KoreHostDraft(address: address))
    }

    func editHost(_ id: String, in model: WorkspaceModel) {
        guard let profile = model.host(id: id) else { return }
        hostSheet = HostSheetRequest(draft: KoreHostDraft(editing: profile, hasSavedToken: model.hasSavedToken(id)))
    }
}

/// Rex's Edit Host sheet (Settings ▸ Remote Hosts): a "Host Details"
/// section with URL and Name, then Remove Host… on the leading side and
/// Cancel and Save on the trailing side. Kore adds the credential a Kore
/// daemon needs: a token, or a pairing code redeemed at the address, and
/// a TLS fingerprint for https:// and ssh:// hosts.
struct HostEditorSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.dismiss) private var dismiss
    @State var draft: KoreHostDraft
    @State private var problem: String?
    @State private var working = false
    @State private var confirmRemove = false
    @FocusState private var focus: Field?

    enum Field { case address, name, token, code, fingerprint }

    private var isEditing: Bool { draft.editingID != nil }
    private var usesCode: Bool { draft.credential == .pairingCode && draft.canUsePairingCode }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 2) {
                Text(isEditing ? "Edit Host" : "Add Remote Host").font(.system(size: 13, weight: .semibold))
                Text("Changes are saved locally on this Mac.").font(.system(size: 11)).foregroundStyle(.secondary)
            }
            .padding(.horizontal, 20).padding(.top, 18).padding(.bottom, 6)
            Form {
                Section("Host Details") {
                    TextField("URL", text: $draft.address, prompt: Text("https://host:8198, ssh://me@host, relay://…, unix://…, kore://pair…"))
                        .focused($focus, equals: .address)
                        .accessibilityLabel("Host URL")
                    TextField("Name", text: $draft.name, prompt: Text(namePlaceholder))
                        .focused($focus, equals: .name)
                        .accessibilityLabel("Host name")
                }
                if !draft.isPairingLink {
                    credentialSection
                }
                if draft.showsFingerprint {
                    Section {
                        TextField("Fingerprint", text: $draft.fingerprint, prompt: Text("sha256:…  (optional)"))
                            .font(.system(size: 12, design: .monospaced))
                            .focused($focus, equals: .fingerprint)
                            .accessibilityLabel("TLS fingerprint")
                    } footer: {
                        Text("The server's SHA-256 certificate fingerprint. Leave it empty to trust the certificate the first time you connect.")
                            .font(.system(size: 11)).foregroundStyle(.secondary)
                    }
                }
                if draft.isPairingLink {
                    Section {
                        Text("Kore redeems the pairing link and saves the token it returns in the Keychain.")
                            .font(.system(size: 11)).foregroundStyle(.secondary)
                    }
                }
            }
            .formStyle(.grouped)
            .scrollDisabled(true)
            if let problem {
                Label(problem, systemImage: "exclamationmark.triangle.fill")
                    .font(.system(size: 11)).foregroundStyle(.red)
                    .lineLimit(3)
                    .padding(.horizontal, 20).padding(.bottom, 6)
                    .accessibilityLabel(Text(problem))
            }
            buttons
                .padding(.horizontal, 20).padding(.bottom, 18).padding(.top, 4)
        }
        .frame(width: 480)
        .fixedSize(horizontal: false, vertical: true)
        .onAppear { focus = draft.address.isEmpty ? .address : (isEditing ? .name : .token) }
        .onChange(of: draft) { _, _ in problem = nil }
        .alert(removeTitle, isPresented: $confirmRemove) {
            Button("Cancel", role: .cancel) {}
            Button("Remove Host", role: .destructive) {
                if let id = draft.editingID { model.removeHost(id) }
                dismiss()
            }
        } message: {
            Text("Removing a host leaves its sessions running on the remote server, and deletes its token from this Mac.")
        }
    }

    @ViewBuilder private var credentialSection: some View {
        Section {
            if draft.canUsePairingCode {
                Picker("Sign In With", selection: $draft.credential) {
                    Text("Token").tag(KoreHostDraft.Credential.token)
                    Text("Pairing Code").tag(KoreHostDraft.Credential.pairingCode)
                }
                .pickerStyle(.segmented)
            }
            if usesCode {
                TextField("Pairing Code", text: $draft.pairingCode, prompt: Text("From `kore pair`"))
                    .font(.system(size: 12, design: .monospaced))
                    .focused($focus, equals: .code)
            } else {
                SecureField("Token", text: $draft.token,
                            prompt: Text(draft.hasSavedToken ? "Saved in the Keychain" : "Daemon token"))
                    .focused($focus, equals: .token)
                    .accessibilityLabel("Token")
            }
        } footer: {
            Text(usesCode
                 ? "The code `kore pair` prints on the server. Kore saves the token it returns in the Keychain."
                 : (isEditing ? "Leave it empty to keep the saved token." : "Saved in the Keychain."))
                .font(.system(size: 11)).foregroundStyle(.secondary)
        }
    }

    private var buttons: some View {
        HStack(spacing: 8) {
            if isEditing {
                Button("Remove Host…") { confirmRemove = true }
                    .disabled(working)
            }
            Spacer()
            if working { ProgressView().controlSize(.small) }
            Button("Cancel", role: .cancel) { dismiss() }
                .keyboardShortcut(.cancelAction)
            Button(primaryTitle) { Task { await submit() } }
                .keyboardShortcut(.defaultAction)
                .buttonStyle(.borderedProminent)
                .disabled(working || draft.address.trimmingCharacters(in: .whitespaces).isEmpty)
        }
        .controlSize(.large)
    }

    private var primaryTitle: String {
        if draft.isPairingLink || usesCode { return "Pair" }
        return isEditing ? "Save" : "Connect"
    }

    private var namePlaceholder: String {
        if case .success(let address) = draft.classified { return address.suggestedName }
        return "Host name"
    }

    private var removeTitle: String {
        let name = draft.editingID.flatMap { model.host(id: $0)?.label } ?? draft.name
        return "Remove “\(name)”?"
    }

    private func submit() async {
        working = true
        defer { working = false }
        if let problem = await model.save(draft) {
            self.problem = problem
        } else {
            dismiss()
        }
    }
}

/// Kore-only: the first connection to an HTTPS host whose certificate the
/// system doesn't trust. Rex asks "Trust This Host?" for an SSH host key;
/// Kore asks the same about the server's certificate and pins its
/// SHA-256 when the person trusts it.
struct TrustPromptSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.dismiss) private var dismiss
    let prompt: KoreTrustPrompt

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: "lock.trianglebadge.exclamationmark")
                    .font(.system(size: 28)).foregroundStyle(.orange)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 4) {
                    Text("Trust This Host?").font(.system(size: 13, weight: .semibold))
                    Text(prompt.detailDescription)
                        .font(.system(size: 11)).foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            VStack(alignment: .leading, spacing: 4) {
                Text(prompt.algorithmLabel).font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary)
                ForEach(prompt.displayLines, id: \.self) { line in
                    Text(line).font(.system(size: 11, design: .monospaced)).textSelection(.enabled)
                }
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(Color.primary.opacity(0.05)))
            .accessibilityElement(children: .combine)
            .accessibilityLabel(Text("SHA-256 fingerprint"))
            HStack(spacing: 8) {
                Button("Copy Fingerprint") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(prompt.copyableFingerprint, forType: .string)
                }
                Spacer()
                Button("Cancel", role: .cancel) {
                    model.trustPrompt = nil
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)
                Button("Trust and Connect") {
                    let accepted = prompt
                    dismiss()
                    Task { await model.trust(accepted) }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
            }
            .controlSize(.large)
        }
        .padding(20)
        .frame(width: 440)
    }
}

// MARK: Sidebar

/// A saved host's header in the sidebar (Rex shows one per host once
/// there is more than one): its name, a status, and a Connection warning
/// button that opens the reason and Retry. A click on another host
/// switches to it; the context menu has Connect or Disconnect, Edit Host
/// and Remove Host….
struct HostHeaderRow: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    let profile: KoreHostProfile
    @State private var hovering = false
    @State private var showsWarning = false

    private var isActive: Bool { model.activeHostID == profile.id }
    private var isPoolConnected: Bool { model.hostPool.state(for: profile.id) == .connected }
    private var isConnecting: Bool {
        model.connectingHostID == profile.id || model.hostPool.state(for: profile.id) == .connecting
    }
    private var failure: String? { model.hostErrors[profile.id] }

    var body: some View {
        HStack(spacing: 6) {
            if let failure, !isConnecting {
                Button { showsWarning.toggle() } label: {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 10)).foregroundStyle(.orange)
                        .frame(width: 16, height: 16)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("Shows connection details and Retry")
                .accessibilityLabel(Text("Connection warning for \(profile.label)"))
                .popover(isPresented: $showsWarning, arrowEdge: .trailing) {
                    HostWarningPopover(name: profile.label, reason: failure) {
                        showsWarning = false
                        Task { await model.connect(toHost: profile.id) }
                    }
                }
            } else {
                Image(systemName: symbol).font(.system(size: 11)).foregroundStyle(theme.secondaryText)
                    .frame(width: 16, height: 16)
                    .accessibilityHidden(true)
            }
            Text(profile.label)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(isActive ? theme.primaryText : theme.secondaryText)
                .lineLimit(1)
            if isConnecting {
                ProgressView().controlSize(.mini)
            } else if isActive {
                Circle().fill(model.host?.online == false ? Color.secondary : Color.green).frame(width: 6, height: 6)
                    .accessibilityLabel(Text("Connected"))
            } else if isPoolConnected {
                Circle().fill(Color.green.opacity(0.65)).frame(width: 5, height: 5)
                    .help("Connected in pool")
                    .accessibilityLabel(Text("Connected in pool"))
            }
            Spacer(minLength: 0)
            Menu { HostMenuItems(profile: profile) } label: {
                Image(systemName: "ellipsis").font(.system(size: 11)).foregroundStyle(theme.secondaryText)
                    .frame(width: 22, height: 18).contentShape(Rectangle())
            }
            .menuStyle(.button)
            .buttonStyle(.plain)
            .menuIndicator(.hidden)
            .fixedSize()
            .help("Host Actions")
            .accessibilityLabel(Text("Host Actions"))
                .opacity(hovering ? 1 : 0)
        }
        .padding(.leading, 16)
        .padding(.trailing, 14)
        .frame(height: 22)
        .contentShape(Rectangle())
        .onTapGesture { if !isActive, !isConnecting { Task { await model.connect(toHost: profile.id) } } }
        .onHover { hovering = $0 }
        .padding(.top, 8)
        .contextMenu { HostMenuItems(profile: profile) }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Text(profile.label))
        .accessibilityValue(Text(isActive ? "Connected" : (isConnecting ? "Connecting" : (failure != nil ? "Couldn’t connect" : ""))))
        .accessibilityHint(Text(isActive ? "" : "Connects to this host"))
        .accessibilityAction(named: Text("Connect")) { Task { await model.connect(toHost: profile.id) } }
    }

    private var symbol: String {
        switch KoreHostRoute.resolve(profile) {
        case .sshTunnel: return "terminal"
        case .relay: return "network"
        case .unixSocket: return "cable.connector"
        case .mosh: return "antenna.radiowaves.left.and.right"
        case .direct(_, let pin): return pin == nil ? "globe" : "lock"
        case .unsupported: return "questionmark.circle"
        }
    }
}

/// Rex's Connection warning popover: what failed and Retry.
struct HostWarningPopover: View {
    let name: String
    let reason: String
    let retry: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Couldn’t connect to \(name)").font(.system(size: 13, weight: .semibold))
            Text(reason).font(.system(size: 12)).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("Retry", action: retry).controlSize(.large).keyboardShortcut(.defaultAction)
            }
        }
        .padding(14)
        .frame(width: 280)
    }
}

/// A host's menu (sidebar header, More button): Connect or Disconnect,
/// Edit Host…, Remove Host….
struct HostMenuItems: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    let profile: KoreHostProfile

    var body: some View {
        let isPooled = model.hostPool.state(for: profile.id) == .connected
        if model.activeHostID == profile.id || model.connectingHostID == profile.id {
            Button("Disconnect") { model.disconnect(host: profile.id) }
        } else {
            Button("Connect") { Task { await model.connect(toHost: profile.id) } }
            if isPooled {
                Button("Disconnect Background Connection") { model.disconnect(host: profile.id) }
            } else {
                Button("Connect in Background") { Task { await model.connectHostInBackground(profile.id) } }
            }
        }
        Divider()
        Button("Edit Host…") { shell.editHost(profile.id, in: model) }
        Button("Remove Host…") { shell.hostToRemove = profile }
    }
}

/// The shell's confirmation for Remove Host… from a menu.
struct RemoveHostAlert: ViewModifier {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: ShellState

    func body(content: Content) -> some View {
        content.alert(
            "Remove “\(shell.hostToRemove?.label ?? "")”?",
            isPresented: Binding(get: { shell.hostToRemove != nil }, set: { if !$0 { shell.hostToRemove = nil } }),
            presenting: shell.hostToRemove
        ) { profile in
            Button("Cancel", role: .cancel) {}
            Button("Remove Host", role: .destructive) { model.removeHost(profile.id) }
        } message: { _ in
            Text("Removing a host leaves its sessions running on the remote server, and deletes its token from this Mac.")
        }
    }
}
#endif

#if os(macOS)
/// Web-style Connect / Pairing screen mirrored 1:1 in official Apple Liquid Glass
/// (`v2/web/src/views/ConnectScreen.tsx`):
/// - Centered Liquid Glass card (`cornerRadius: 24`)
/// - Unified `KoreLogoMark(size: 40)` + `"Kore"` + `"多机终端与 Agent 协作工作台"`
/// - Inset Quick Pairing (`快速配对 (kore://pair)`) box + `"配对"` glass button
/// - Manual Server URL, Bearer Token (with eye reveal toggle), Profile Name, and `"连接并保存 →"` glass CTA
/// - Saved hosts quick-connect Liquid Glass card right below when hosts exist
struct ConnectEmptyState: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme

    @State private var pairURI = ""
    @State private var serverURL = "http://127.0.0.1:8198"
    @State private var token = ""
    @State private var profileName = ""
    @State private var showToken = false
    @State private var busy = false
    @State private var switchingHostID: String?
    @State private var localError: String?

    private var sortedHosts: [KoreHostProfile] {
        KoreHostDirectory.ordered(model.hosts, active: model.activeHostID)
    }

    private var errorText: String? {
        localError ?? model.error
    }

    var body: some View {
        ScrollView {
            VStack(spacing: 16) {
                if let connectingID = model.connectingHostID {
                    connectingCard(hostID: connectingID)
                } else {
                    mainConnectCard
                    if !sortedHosts.isEmpty {
                        savedHostsCard
                    }
                }
            }
            .frame(maxWidth: 444)
            .padding(.horizontal, 20)
            .padding(.vertical, 32)
            .frame(maxWidth: .infinity, minHeight: 520)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func connectingCard(hostID: String) -> some View {
        VStack(spacing: 14) {
            KoreLogoMark(size: 44)
            Text("正在连接到 \(model.host(id: hostID)?.label ?? "主机")…")
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(theme.primaryText)
            ProgressView()
                .controlSize(.regular)
            Button("取消") {
                model.disconnect(host: hostID)
            }
            .koreGlassButton()
            .controlSize(.regular)
        }
        .padding(28)
        .frame(maxWidth: .infinity)
        .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
        .shadow(color: .black.opacity(scheme == .dark ? 0.35 : 0.12), radius: 24, y: 10)
    }

    private var mainConnectCard: some View {
        VStack(alignment: .leading, spacing: 18) {
            // Header: Unified KoreLogoMark + Title + Subtitle
            HStack(spacing: 14) {
                KoreLogoMark(size: 40)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Kore")
                        .font(.system(size: 19, weight: .semibold))
                        .foregroundStyle(theme.primaryText)
                    Text("多机终端与 Agent 协作工作台")
                        .font(.system(size: 12))
                        .foregroundStyle(theme.secondaryText)
                }
                Spacer(minLength: 0)
            }

            if let errorText, !errorText.isEmpty {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "exclamationmark.shield.fill")
                        .font(.system(size: 13))
                        .foregroundStyle(.red)
                        .padding(.top, 1)
                    Text(errorText)
                        .font(.system(size: 12))
                        .foregroundStyle(.red)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 4)
                    Button {
                        localError = nil
                        model.error = nil
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(.red.opacity(0.8))
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
                .background(Color.red.opacity(scheme == .dark ? 0.18 : 0.10), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(Color.red.opacity(0.28), lineWidth: 0.75)
                )
            }

            // Inset Quick Pairing (kore://pair) section
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 6) {
                    Image(systemName: "link")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Color(red: 215/255, green: 119/255, blue: 87/255))
                    Text("快速配对 (kore://pair)")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                }

                KoreGlassContainer(spacing: 6) {
                    HStack(spacing: 8) {
                        TextField("粘贴 kore://pair?... 配对 URI", text: $pairURI)
                            .textFieldStyle(.plain)
                            .font(.system(size: 12, design: .monospaced))
                            .padding(.horizontal, 10)
                            .frame(height: 32)
                            .background(fieldBackground, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                            .overlay(fieldBorder(cornerRadius: 9))
                            .onChange(of: pairURI) { _, val in
                                autofillFromPairingURI(val)
                            }
                            .onSubmit {
                                Task { await submitPair() }
                            }

                        Button {
                            Task { await submitPair() }
                        } label: {
                            Text("配对")
                                .font(.system(size: 12, weight: .medium))
                                .padding(.horizontal, 10)
                                .frame(height: 32)
                        }
                        .koreGlassButton()
                        .disabled(busy || pairURI.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            }
            .padding(12)
            .background(
                (scheme == .dark ? Color.white.opacity(0.04) : Color.black.opacity(0.03)),
                in: RoundedRectangle(cornerRadius: 14, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .strokeBorder(theme.divider, lineWidth: 0.75)
            )

            // Manual Connection Form
            VStack(alignment: .leading, spacing: 12) {
                VStack(alignment: .leading, spacing: 5) {
                    Text("服务器地址 (Server URL)")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                    TextField("http:// / https:// / ssh:// / mosh:// / relay://", text: $serverURL)
                        .textFieldStyle(.plain)
                        .font(.system(size: 13, design: .monospaced))
                        .padding(.horizontal, 11)
                        .frame(height: 36)
                        .background(fieldBackground, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(fieldBorder(cornerRadius: 10))
                        .onSubmit { Task { await submitManual() } }
                }

                VStack(alignment: .leading, spacing: 5) {
                    Text("访问令牌 (Bearer Token)")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                    HStack(spacing: 6) {
                        Group {
                            if showToken {
                                TextField("输入 Daemon Bearer Token", text: $token)
                            } else {
                                SecureField("输入 Daemon Bearer Token", text: $token)
                            }
                        }
                        .textFieldStyle(.plain)
                        .font(.system(size: 13, design: .monospaced))
                        .onSubmit { Task { await submitManual() } }

                        Button {
                            showToken.toggle()
                        } label: {
                            Image(systemName: showToken ? "eye.slash" : "eye")
                                .font(.system(size: 12))
                                .foregroundStyle(theme.secondaryText)
                                .frame(width: 24, height: 24)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help(showToken ? "隐藏 Token" : "显示 Token")
                    }
                    .padding(.leading, 11)
                    .padding(.trailing, 6)
                    .frame(height: 36)
                    .background(fieldBackground, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(fieldBorder(cornerRadius: 10))
                }

                VStack(alignment: .leading, spacing: 5) {
                    HStack(spacing: 4) {
                        Text("配置名称")
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(theme.secondaryText)
                        Text("(可选)")
                            .font(.system(size: 11))
                            .foregroundStyle(theme.tertiaryText)
                    }
                    TextField("例如：主工作站 / GPU 集群", text: $profileName)
                        .textFieldStyle(.plain)
                        .font(.system(size: 13))
                        .padding(.horizontal, 11)
                        .frame(height: 36)
                        .background(fieldBackground, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(fieldBorder(cornerRadius: 10))
                        .onSubmit { Task { await submitManual() } }
                }

                Button {
                    Task { await submitManual() }
                } label: {
                    HStack(spacing: 6) {
                        if busy {
                            ProgressView().controlSize(.small)
                            Text("正在连接…")
                        } else {
                            Text("连接并保存")
                            Image(systemName: "arrow.right")
                                .font(.system(size: 12, weight: .semibold))
                        }
                    }
                    .font(.system(size: 13.5, weight: .semibold))
                    .frame(maxWidth: .infinity)
                    .frame(height: 38)
                }
                .koreGlassButton(prominent: true)
                .disabled(busy || serverURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .padding(.top, 4)
            }
        }
        .padding(24)
        .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
        .shadow(color: .black.opacity(scheme == .dark ? 0.36 : 0.11), radius: 26, y: 10)
    }

    private var savedHostsCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("已保存的服务器")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(theme.secondaryText)
                Spacer()
                Text("\(sortedHosts.count) 个")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(theme.tertiaryText)
            }
            .padding(.horizontal, 4)

            VStack(spacing: 8) {
                ForEach(sortedHosts) { profile in
                    let isLoading = switchingHostID == profile.id
                    HStack(spacing: 10) {
                        Button {
                            Task {
                                localError = nil
                                switchingHostID = profile.id
                                await model.connect(toHost: profile.id)
                                switchingHostID = nil
                                if !model.connected {
                                    localError = model.hostErrors[profile.id] ?? model.error
                                }
                            }
                        } label: {
                            HStack(spacing: 10) {
                                ZStack {
                                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                                        .fill(scheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.05))
                                    if isLoading {
                                        ProgressView().controlSize(.small)
                                    } else {
                                        Image(systemName: "server.rack")
                                            .font(.system(size: 13))
                                            .foregroundStyle(theme.primaryText)
                                    }
                                }
                                .frame(width: 32, height: 32)

                                VStack(alignment: .leading, spacing: 2) {
                                    Text(profile.label)
                                        .font(.system(size: 12.5, weight: .medium))
                                        .foregroundStyle(theme.primaryText)
                                        .lineLimit(1)
                                    Text(profile.primaryEndpoint ?? "")
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(theme.secondaryText)
                                        .lineLimit(1)
                                }
                                Spacer(minLength: 4)
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .disabled(busy || isLoading)

                        Button {
                            shell.editHost(profile.id, in: model)
                        } label: {
                            Image(systemName: "pencil")
                                .font(.system(size: 11))
                                .foregroundStyle(theme.secondaryText)
                                .frame(width: 26, height: 26)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help("编辑服务器配置")

                        Button {
                            shell.hostToRemove = profile
                        } label: {
                            Image(systemName: "trash")
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                                .frame(width: 26, height: 26)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help("删除服务器配置")
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 8)
                    .background(
                        (scheme == .dark ? Color.white.opacity(0.045) : Color.black.opacity(0.03)),
                        in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(theme.divider, lineWidth: 0.6)
                    )
                }
            }
        }
        .padding(16)
        .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .shadow(color: .black.opacity(scheme == .dark ? 0.28 : 0.08), radius: 18, y: 8)
    }

    private var fieldBackground: Color {
        scheme == .dark ? Color.white.opacity(0.06) : Color.white.opacity(0.72)
    }

    private func fieldBorder(cornerRadius: CGFloat) -> some View {
        RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
            .strokeBorder(scheme == .dark ? Color.white.opacity(0.11) : Color.black.opacity(0.10), lineWidth: 0.75)
    }

    private func autofillFromPairingURI(_ raw: String) {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.lowercased().hasPrefix("kore://"),
              let parsed = try? KorePairingURI(parsing: trimmed) else { return }
        if let first = parsed.addrs.first, !first.isEmpty {
            serverURL = first
        }
        if let label = parsed.name, !label.isEmpty {
            profileName = label
        }
        localError = nil
    }

    private func submitPair() async {
        let trimmed = pairURI.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !busy else { return }
        localError = nil
        busy = true
        defer { busy = false }
        if let err = await model.pairAndConnect(uriString: trimmed, label: profileName.isEmpty ? nil : profileName) {
            localError = err
        }
    }

    private func submitManual() async {
        let trimmedURL = serverURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedURL.isEmpty, !busy else { return }
        localError = nil
        busy = true
        defer { busy = false }
        if let err = await model.connectAndSave(urlString: trimmedURL, token: token, name: profileName) {
            localError = err
        }
    }
}

/// Hosts & Pairing Manager sheet opened from the sidebar footer `主机` button.
struct HostsManagerSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState
    @Environment(\.dismiss) private var dismiss
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var scheme

    @State private var pairInput = ""
    @State private var pairError: String?
    @State private var pairing = false

    private var orderedHosts: [KoreHostProfile] {
        KoreHostDirectory.ordered(model.hosts, active: model.activeHostID)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                HStack(spacing: 8) {
                    Image(systemName: "server.rack")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(Color.accentColor)
                    Text("主机与配对管理")
                        .font(.system(size: 15, weight: .semibold))
                }
                Spacer()
                Button {
                    dismiss()
                    shell.addHost()
                } label: {
                    Label("添加主机", systemImage: "plus")
                        .font(.system(size: 12, weight: .medium))
                }
                .koreGlassButton(prominent: true)
                .controlSize(.small)

                Button { dismiss() } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11, weight: .semibold))
                        .frame(width: 24, height: 24)
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
            }

            // Quick pairing row
            HStack(spacing: 8) {
                Image(systemName: "link")
                    .font(.system(size: 11))
                    .foregroundStyle(Color(red: 215/255, green: 119/255, blue: 87/255))
                TextField("粘贴 kore://pair?... 快速配对新主机", text: $pairInput)
                    .textFieldStyle(.plain)
                    .font(.system(size: 12, design: .monospaced))
                    .onSubmit { Task { await redeemPair() } }
                Button(pairing ? "配对中…" : "配对") {
                    Task { await redeemPair() }
                }
                .koreGlassButton()
                .controlSize(.small)
                .disabled(pairing || pairInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .background(
                (scheme == .dark ? Color.white.opacity(0.06) : Color.black.opacity(0.04)),
                in: RoundedRectangle(cornerRadius: 10, style: .continuous)
            )

            if let pairError {
                Text(pairError)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.red)
            }

            ScrollView {
                LazyVStack(spacing: 8) {
                    if orderedHosts.isEmpty {
                        VStack(spacing: 8) {
                            Image(systemName: "network")
                                .font(.system(size: 26, weight: .light))
                                .foregroundStyle(.secondary)
                            Text("尚未保存远程主机")
                                .font(.system(size: 13, weight: .medium))
                            Text("粘贴 kore://pair 链接或点击右上角“添加主机”接入更多机器。")
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 32)
                    } else {
                        ForEach(orderedHosts) { profile in
                            hostRow(profile)
                        }
                    }
                }
            }
            .frame(minHeight: 180, maxHeight: 320)
        }
        .padding(20)
        .frame(width: 500)
    }

    private func hostRow(_ profile: KoreHostProfile) -> some View {
        let isActive = model.activeHostID == profile.id && model.connected
        let isConnecting = model.connectingHostID == profile.id
        let poolState = model.hostPool.state(for: profile.id)
        let isPooled = poolState == .connected

        return HStack(spacing: 10) {
            Circle()
                .fill(isActive ? Color.green : (isPooled ? Color.green.opacity(0.6) : (model.hostErrors[profile.id] != nil ? Color.red : Color.secondary.opacity(0.4))))
                .frame(width: 8, height: 8)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(profile.label)
                        .font(.system(size: 13, weight: .medium))
                        .lineLimit(1)
                    if isActive {
                        Text("当前活动")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(.green)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(Color.green.opacity(0.14), in: Capsule())
                    } else if isPooled {
                        Text("后台已连")
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(Color.primary.opacity(0.08), in: Capsule())
                    }
                }
                Text(profile.primaryEndpoint ?? "")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                if let err = model.hostErrors[profile.id] {
                    Text(err)
                        .font(.system(size: 10.5))
                        .foregroundStyle(.orange)
                        .lineLimit(2)
                }
            }

            Spacer(minLength: 6)

            if isConnecting {
                ProgressView().controlSize(.small)
            } else if isActive {
                Button("断开") { model.disconnect(host: profile.id) }
                    .koreGlassButton()
                    .controlSize(.small)
            } else {
                Button("连接") {
                    Task {
                        await model.connect(toHost: profile.id)
                        if model.connected { dismiss() }
                    }
                }
                .koreGlassButton()
                .controlSize(.small)
            }

            Button {
                dismiss()
                shell.editHost(profile.id, in: model)
            } label: {
                Image(systemName: "pencil")
                    .font(.system(size: 12))
            }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .help("编辑")

            Button {
                shell.hostToRemove = profile
            } label: {
                Image(systemName: "trash")
                    .font(.system(size: 12))
            }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .help("移除")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(
            (scheme == .dark ? Color.white.opacity(0.045) : Color.black.opacity(0.03)),
            in: RoundedRectangle(cornerRadius: 12, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(theme.divider, lineWidth: 0.6)
        )
    }

    private func redeemPair() async {
        pairError = nil
        pairing = true
        defer { pairing = false }
        if let err = await model.pairAndConnect(uriString: pairInput) {
            pairError = err
        } else {
            pairInput = ""
            dismiss()
        }
    }
}
#endif
