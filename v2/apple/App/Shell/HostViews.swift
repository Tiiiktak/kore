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
/// The window's content with no connection: connecting progress, the
/// last failure, or Add Remote Host and the saved hosts.
struct ConnectEmptyState: View {
    @EnvironmentObject private var model: WorkspaceModel
    @EnvironmentObject private var shell: ShellState

    var body: some View {
        if let id = model.connectingHostID {
            ContentUnavailableView {
                Label("Connecting to \(model.host(id: id)?.label ?? "host")…", systemImage: "network")
            } description: {
                ProgressView().controlSize(.small)
            } actions: {
                Button("Cancel") { model.disconnect(host: id) }.koreGlassButton()
            }
        } else {
            ContentUnavailableView {
                VStack(spacing: 12) {
                    KoreLogoMark(size: 56)
                    Text(model.hosts.isEmpty ? "Connect to Kore" : "Not Connected")
                        .font(.title2.weight(.semibold))
                }
            } description: {
                Text(model.hosts.isEmpty
                     ? "Add a Kore HTTP, HTTPS or ssh:// address, or paste a kore://pair link, to see its sessions."
                     : "Choose a saved host, or add another.")
            } actions: {
                VStack(spacing: 10) {
                    if !model.hosts.isEmpty {
                        Menu("Connect To") {
                            ForEach(model.hosts) { profile in
                                Button(profile.label) { Task { await model.connect(toHost: profile.id) } }
                            }
                        }
                        .fixedSize()
                        .koreGlassButton(prominent: true)
                    }
                    Button("Add Remote Host…") { shell.addHost() }
                        .koreGlassButton(prominent: model.hosts.isEmpty)
                }
            }
        }
    }
}
#endif
