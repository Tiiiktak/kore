#if os(iOS)
import SwiftUI
import UIKit
import KoreDesign
import KoreProtocol
import KoreTerminalCore

// MARK: - 1. Web-Style Liquid Glass Connect & Pairing Screen (iPhone & iPad)

struct IOSWebGlassConnectScreen: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject private var hostStore = IOSHostStore.shared
    @ObservedObject private var lifecycle = IOSAppLifecycleCoordinator.shared
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme

    @State private var pairURI = ""
    @State private var serverURL = "http://127.0.0.1:8198"
    @State private var token = ""
    @State private var profileName = ""
    @State private var showToken = false
    @State private var busy = false
    @State private var switchingHostID: String?
    @State private var localError: String?
    @State private var showQRScanner = false

    private var errorText: String? { localError ?? model.error }

    private var canvasBackground: Color {
        colorScheme == .dark
            ? Color(koreHex: KorePalette.groupedCanvasDark)
            : Color(koreHex: KorePalette.groupedCanvasLight)
    }

    var body: some View {
        ZStack {
            LuminousGlassBackdrop(ignoresSafeArea: true)

            ScrollView {
                VStack(spacing: 16) {
                    mainConnectCard

                    if !hostStore.hosts.isEmpty {
                        savedHostsCard
                    }
                }
                .frame(maxWidth: 444)
                .padding(.horizontal, 18)
                .padding(.vertical, 28)
                .frame(maxWidth: .infinity)
            }
            .koreScrollEdgeSoft(.vertical)
        }
        .onAppear { hostStore.reload() }
        .sheet(isPresented: $showQRScanner) {
            IOSQRCodeScannerSheet { scanned in
                pairURI = scanned
                autofillFromPairingURI(scanned)
                showQRScanner = false
            }
        }
    }

    private var mainConnectCard: some View {
        VStack(alignment: .leading, spacing: 16) {
            // Header
            HStack(spacing: 12) {
                KoreLogoMark(size: 40)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Kore")
                        .font(.system(size: 20, weight: .semibold))
                        .foregroundStyle(theme.primaryText)
                    Text("多机终端与 Agent 协作工作台")
                        .font(.system(size: 12.5))
                        .foregroundStyle(theme.secondaryText)
                }
                Spacer(minLength: 0)
            }

            if let errorText, !errorText.isEmpty {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "exclamationmark.shield.fill")
                        .font(.system(size: 14))
                        .foregroundStyle(.red)
                    Text(errorText)
                        .font(.system(size: 12.5))
                        .foregroundStyle(.red)
                    Spacer(minLength: 4)
                    Button {
                        localError = nil
                        model.error = nil
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.red.opacity(0.8))
                    }
                    .buttonStyle(.plain)
                }
                .padding(10)
                .background(Color.red.opacity(colorScheme == .dark ? 0.18 : 0.10), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }

            // Inset Quick Pairing (kore://pair) + VisionKit QR Scan
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 6) {
                    Image(systemName: "link")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(Color.accentColor)
                    Text("快速配对 (kore://pair)")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                    Spacer()
                    Button {
                        showQRScanner = true
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "qrcode.viewfinder")
                                .font(.system(size: 12, weight: .semibold))
                            Text("扫码")
                                .font(.system(size: 11.5, weight: .medium))
                        }
                        .foregroundStyle(Color.accentColor)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(Color.accentColor.opacity(0.12), in: Capsule())
                    }
                    .buttonStyle(.plain)
                }

                KoreGlassContainer(spacing: 6) {
                    HStack(spacing: 8) {
                        TextField("粘贴 kore://pair?... 配对 URI", text: $pairURI)
                            .font(.system(size: 13, design: .monospaced))
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .padding(.horizontal, 10)
                            .frame(height: 36)
                            .background(fieldBackground, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .onChange(of: pairURI) { _, val in
                                autofillFromPairingURI(val)
                            }

                        Button {
                            Task { await submitPair() }
                        } label: {
                            Text("配对")
                                .font(.system(size: 13, weight: .semibold))
                                .padding(.horizontal, 12)
                                .frame(height: 36)
                        }
                        .koreGlassButton()
                        .disabled(busy || pairURI.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            }
            .padding(12)
            .background(
                colorScheme == .dark ? Color.white.opacity(0.05) : Color.black.opacity(0.035),
                in: RoundedRectangle(cornerRadius: 14, style: .continuous)
            )

            // Manual Server URL / Token / Name Form
            VStack(alignment: .leading, spacing: 12) {
                VStack(alignment: .leading, spacing: 5) {
                    Text("服务器地址 (Server URL)")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                    TextField("https://host:8198 或 relay://...", text: $serverURL)
                        .font(.system(size: 14, design: .monospaced))
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .padding(.horizontal, 12)
                        .frame(height: 40)
                        .background(fieldBackground, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                }

                VStack(alignment: .leading, spacing: 5) {
                    Text("访问令牌 (Bearer Token)")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                    HStack(spacing: 6) {
                        Group {
                            if showToken {
                                TextField("输入 Daemon Bearer Token", text: $token)
                            } else {
                                SecureField("输入 Daemon Bearer Token", text: $token)
                            }
                        }
                        .font(.system(size: 14, design: .monospaced))
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()

                        Button {
                            showToken.toggle()
                        } label: {
                            Image(systemName: showToken ? "eye.slash" : "eye")
                                .font(.system(size: 14))
                                .foregroundStyle(theme.secondaryText)
                                .frame(width: 30, height: 30)
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(.leading, 12)
                    .padding(.trailing, 6)
                    .frame(height: 40)
                    .background(fieldBackground, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                }

                VStack(alignment: .leading, spacing: 5) {
                    Text("配置名称 (可选)")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                    TextField("例如：主工作站 / GPU 集群", text: $profileName)
                        .font(.system(size: 14))
                        .padding(.horizontal, 12)
                        .frame(height: 40)
                        .background(fieldBackground, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                }

                Button {
                    Task { await submitManual() }
                } label: {
                    HStack(spacing: 6) {
                        if busy {
                            ProgressView().tint(.white)
                            Text("正在连接…")
                        } else {
                            Text("连接并保存")
                            Image(systemName: "arrow.right")
                                .font(.system(size: 13, weight: .semibold))
                        }
                    }
                    .font(.system(size: 15, weight: .semibold))
                    .frame(maxWidth: .infinity)
                    .frame(height: 44)
                }
                .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
                .disabled(busy || serverURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .padding(.top, 4)
            }
        }
        .padding(20)
        .background(ShellColors.cardSurface(colorScheme), in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 20, style: .continuous)
                .strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
        )
    }

    private var savedHostsCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("已保存的服务器")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)
                Spacer()
                Text("\(hostStore.hosts.count) 个")
                    .font(.system(size: 11.5, design: .monospaced))
                    .foregroundStyle(theme.tertiaryText)
            }

            VStack(spacing: 8) {
                ForEach(hostStore.hosts) { profile in
                    let isLoading = switchingHostID == profile.id
                    HStack(spacing: 10) {
                        Button {
                            Task {
                                localError = nil
                                switchingHostID = profile.id
                                lifecycle.markUserConnecting()
                                await hostStore.connect(model, to: profile)
                                switchingHostID = nil
                                if !model.connected {
                                    localError = model.error ?? "连接失败，请检查网络或 Token"
                                }
                            }
                        } label: {
                            HStack(spacing: 10) {
                                ZStack {
                                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                                        .fill(fieldBackground)
                                    if isLoading {
                                        ProgressView()
                                    } else {
                                        Image(systemName: "server.rack")
                                            .font(.system(size: 14))
                                            .foregroundStyle(theme.primaryText)
                                    }
                                }
                                .frame(width: 36, height: 36)

                                VStack(alignment: .leading, spacing: 2) {
                                    Text(profile.label)
                                        .font(.system(size: 14, weight: .medium))
                                        .foregroundStyle(theme.primaryText)
                                        .lineLimit(1)
                                    Text(profile.primaryEndpoint ?? "")
                                        .font(.system(size: 11.5, design: .monospaced))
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
                            try? hostStore.remove(id: profile.id)
                        } label: {
                            Image(systemName: "trash")
                                .font(.system(size: 13))
                                .foregroundStyle(.secondary)
                                .frame(width: 32, height: 32)
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(10)
                    .background(
                        ShellColors.chromeControl(colorScheme),
                        in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                    )
                }
            }
        }
        .padding(16)
        .background(ShellColors.cardSurface(colorScheme), in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 20, style: .continuous)
                .strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
        )
    }

    private var fieldBackground: Color {
        colorScheme == .dark ? Color.white.opacity(0.08) : Color.white.opacity(0.76)
    }

    private func autofillFromPairingURI(_ raw: String) {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.lowercased().hasPrefix("kore://"),
              let parsed = try? KorePairingURI(parsing: trimmed) else { return }
        if let first = parsed.addrs.first, !first.isEmpty { serverURL = first }
        if let label = parsed.name, !label.isEmpty { profileName = label }
        localError = nil
    }

    private func submitPair() async {
        let trimmed = pairURI.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !busy else { return }
        localError = nil
        busy = true
        defer { busy = false }
        do {
            let host = try await hostStore.pair(
                input: trimmed,
                address: serverURL,
                fingerprint: nil,
                label: profileName.isEmpty ? nil : profileName
            )
            lifecycle.markUserConnecting()
            await hostStore.connect(model, to: host)
            if !model.connected {
                localError = model.error ?? "配对成功但连接失败"
            }
        } catch {
            localError = error.localizedDescription
        }
    }

    private func submitManual() async {
        let trimmedURL = serverURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedURL.isEmpty, !busy else { return }
        localError = nil
        busy = true
        defer { busy = false }
        let label = profileName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? (URL(string: trimmedURL)?.host ?? trimmedURL)
            : profileName.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            let saved = try hostStore.save(
                label: label,
                endpoint: trimmedURL,
                fingerprint: nil,
                token: token.trimmingCharacters(in: .whitespacesAndNewlines),
                makeDefault: true
            )
            lifecycle.markUserConnecting()
            await hostStore.connect(model, to: saved)
            if !model.connected {
                localError = model.error ?? "连接或鉴权失败，请检查地址与 Bearer Token"
            }
        } catch {
            localError = error.localizedDescription
        }
    }
}

// MARK: - 2. Liquid Glass Agent Launcher / New Terminal Sheet

struct IOSNewTerminalSheet: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @ObservedObject private var hostStore = IOSHostStore.shared
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme

    var defaultCwd: String? = nil
    var onCreatedBlock: ((String) -> Void)? = nil

    @State private var selectedHostID: String = ""
    @State private var cwd: String = "~"
    @State private var selectedPresetID: String = "shell"
    @State private var customName: String = ""
    @State private var customCommand: String = ""
    @State private var launching = false

    private var activePreset: KoreAgentPreset {
        KoreAgentPreset.all.first { $0.id == selectedPresetID } ?? KoreAgentPreset.all[0]
    }

    private var recentDirs: [String] {
        model.recentWorkingDirectories(forHostID: selectedHostID.isEmpty ? nil : selectedHostID)
    }

    private var submitLabel: String {
        let trimmed = customCommand.trimmingCharacters(in: .whitespacesAndNewlines)
        if activePreset.driver != "shell" && trimmed.isEmpty {
            return "启动 \(activePreset.label)"
        }
        return "新建终端"
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if !hostStore.hosts.isEmpty {
                        VStack(alignment: .leading, spacing: 8) {
                            Text("目标主机")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(theme.secondaryText)
                            ScrollView(.horizontal, showsIndicators: false) {
                                HStack(spacing: 8) {
                                    ForEach(hostStore.hosts) { host in
                                        let selected = selectedHostID == host.id
                                        Button {
                                            selectedHostID = host.id
                                        } label: {
                                            HStack(spacing: 6) {
                                                Circle()
                                                    .fill(hostStore.activeHostID == host.id ? Color.green : Color.secondary)
                                                    .frame(width: 7, height: 7)
                                                Text(host.label)
                                                    .font(.system(size: 13, weight: selected ? .semibold : .regular))
                                                    .foregroundStyle(selected ? Color.accentColor : theme.primaryText)
                                            }
                                            .padding(.horizontal, 12)
                                            .frame(height: 32)
                                            .background(
                                                Capsule().fill(selected ? Color.accentColor.opacity(0.16) : fieldBg)
                                            )
                                            .overlay(
                                                Capsule().strokeBorder(selected ? Color.accentColor.opacity(0.45) : ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
                                            )
                                        }
                                        .buttonStyle(.plain)
                                    }
                                }
                            }
                        }
                    }

                    // Agent Presets (calm flat selection tiles inside system sheet)
                    VStack(alignment: .leading, spacing: 8) {
                        Text("启动预设 (Agent / Shell)")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(theme.secondaryText)
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 102), spacing: 8)], spacing: 8) {
                            ForEach(KoreAgentPreset.all) { preset in
                                let isSelected = selectedPresetID == preset.id && customCommand.trimmingCharacters(in: .whitespaces).isEmpty
                                Button {
                                    withAnimation(.easeOut(duration: 0.16)) {
                                        selectedPresetID = preset.id
                                        customCommand = ""
                                    }
                                } label: {
                                    HStack(spacing: 6) {
                                        KoreAgentBrandIcon(
                                            provider: preset.driver,
                                            size: 14,
                                            monochromeColor: nil
                                        )
                                        Text(preset.label)
                                            .font(.system(size: 13, weight: isSelected ? .semibold : .medium))
                                            .foregroundStyle(isSelected ? Color.accentColor : theme.primaryText)
                                            .lineLimit(1)
                                    }
                                    .frame(maxWidth: .infinity)
                                    .frame(height: 36)
                                    .background(
                                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                                            .fill(isSelected ? Color.accentColor.opacity(0.16) : fieldBg)
                                    )
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                                            .strokeBorder(isSelected ? Color.accentColor.opacity(0.55) : ShellColors.cardBorder(colorScheme), lineWidth: isSelected ? 1.0 : 0.5)
                                    )
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }

                    // Working Directory + Recent Chips
                    VStack(alignment: .leading, spacing: 8) {
                        Text("工作目录")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(theme.secondaryText)
                        HStack(spacing: 8) {
                            Image(systemName: "folder")
                                .foregroundStyle(theme.secondaryText)
                            TextField("~ 或工作目录路径", text: $cwd)
                                .font(.system(size: 14, design: .monospaced))
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }
                        .padding(.horizontal, 12)
                        .frame(height: 40)
                        .background(fieldBg, in: RoundedRectangle(cornerRadius: 11, style: .continuous))

                        if !recentDirs.isEmpty {
                            ScrollView(.horizontal, showsIndicators: false) {
                                HStack(spacing: 6) {
                                    ForEach(recentDirs, id: \.self) { dir in
                                        let short = dir == "~" ? "~" : ((dir as NSString).lastPathComponent.isEmpty ? dir : (dir as NSString).lastPathComponent)
                                        Button {
                                            cwd = dir
                                        } label: {
                                            Text(short)
                                                .font(.system(size: 12, design: .monospaced))
                                                .foregroundStyle(model.normalizeProjectPath(cwd) == dir ? theme.primaryText : theme.secondaryText)
                                                .padding(.horizontal, 10)
                                                .padding(.vertical, 5)
                                                .background(fieldBg, in: Capsule())
                                        }
                                        .buttonStyle(.plain)
                                    }
                                }
                            }
                        }
                    }

                    // Custom Name & Command
                    VStack(alignment: .leading, spacing: 8) {
                        Text("高级选项")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(theme.secondaryText)
                        TextField("自定义名称（可选）", text: $customName)
                            .font(.system(size: 14))
                            .padding(.horizontal, 12)
                            .frame(height: 40)
                            .background(fieldBg, in: RoundedRectangle(cornerRadius: 11, style: .continuous))

                        TextField("自定义命令（可选，如 claude --resume）", text: $customCommand)
                            .font(.system(size: 14, design: .monospaced))
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .padding(.horizontal, 12)
                            .frame(height: 40)
                            .background(fieldBg, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                    }

                    Button {
                        Task { await launch() }
                    } label: {
                        HStack(spacing: 8) {
                            if launching {
                                ProgressView().tint(.white)
                            } else {
                                KoreAgentBrandIcon(provider: activePreset.driver, size: 14, monochromeColor: .white)
                            }
                            Text(submitLabel)
                                .font(.system(size: 15, weight: .semibold))
                        }
                        .frame(maxWidth: .infinity)
                        .frame(height: 44)
                    }
                    .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
                    .disabled(launching || !model.connected)

                    // Quick Utility Launchers (Files Explorer & Preview Browser)
                    HStack(spacing: 10) {
                        Button {
                            let targetPath = cwd.trimmingCharacters(in: .whitespacesAndNewlines)
                            dismiss()
                            shell.openFiles(path: targetPath.isEmpty ? "~" : targetPath)
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "folder")
                                    .font(.system(size: 13, weight: .medium))
                                Text("打开文件浏览器")
                                    .font(.system(size: 13, weight: .medium))
                            }
                            .foregroundStyle(theme.primaryText)
                            .frame(maxWidth: .infinity)
                            .frame(height: 38)
                            .background(fieldBg, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5))
                        }
                        .buttonStyle(.plain)
                        .disabled(!model.connected)

                        Button {
                            dismiss()
                            shell.openBrowser()
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "globe")
                                    .font(.system(size: 13, weight: .medium))
                                Text("打开预览浏览器")
                                    .font(.system(size: 13, weight: .medium))
                            }
                            .foregroundStyle(theme.primaryText)
                            .frame(maxWidth: .infinity)
                            .frame(height: 38)
                            .background(fieldBg, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5))
                        }
                        .buttonStyle(.plain)
                        .disabled(!model.connected)
                    }
                }
                .padding(18)
            }
            .navigationTitle("新建终端 / Agent")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("关闭") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .onAppear {
            selectedHostID = hostStore.activeHostID ?? hostStore.hosts.first?.id ?? ""
            cwd = defaultCwd?.isEmpty == false ? defaultCwd! : "~"
        }
    }

    private var fieldBg: Color {
        colorScheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.05)
    }

    private func launch() async {
        guard !launching else { return }
        launching = true
        defer { launching = false }
        if !selectedHostID.isEmpty, selectedHostID != hostStore.activeHostID,
           let target = hostStore.hosts.first(where: { $0.id == selectedHostID }) {
            await hostStore.connect(model, to: target)
        }
        let trimmedCmd = customCommand.trimmingCharacters(in: .whitespacesAndNewlines)
        let cmdParts: [String]? = !trimmedCmd.isEmpty
            ? trimmedCmd.split(whereSeparator: \.isWhitespace).map(String.init)
            : activePreset.command
        let provider: String? = (trimmedCmd.isEmpty && activePreset.driver != "shell") ? activePreset.driver : nil
        let ok = await model.launchTerminal(
            hostID: nil,
            cwd: cwd,
            label: customName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : customName,
            command: cmdParts,
            provider: provider
        )
        if ok {
            shell.mainView = .workspace
            if let bid = model.selectedBlock {
                onCreatedBlock?(bid)
            }
            dismiss()
        }
    }
}

// MARK: - 3. iPhone Home View (Projects | Overview + Workspace/Activity/Project)

struct IOSWebGlassHomeView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @ObservedObject private var hostStore = IOSHostStore.shared
    @ObservedObject private var unreadTracker = IOSUnreadTracker.shared
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme

    let onSelectBlock: (String) -> Void
    let onOpenSettings: () -> Void
    let onOpenConnect: () -> Void

    @State private var searchText = ""
    @State private var refreshing = false
    @State private var showPinAlert = false
    @State private var pinPathText = "~"
    @Namespace private var homeNS
    @Namespace private var modeNS

    private var needsAttention: Bool {
        model.allPaneIDs.contains { bid in
            let st = IOSActivityState(block: model.block(bid), pane: model.terminalPanes[bid])
            return st == .blocked || st == .error
        }
    }

    private var doneSomewhere: Bool {
        model.allPaneIDs.contains { bid in
            IOSActivityState(block: model.block(bid), pane: model.terminalPanes[bid]) == .done
        }
    }

    private var canvasBackground: Color {
        colorScheme == .dark
            ? Color(koreHex: KorePalette.groupedCanvasDark)
            : Color(koreHex: KorePalette.groupedCanvasLight)
    }

    var body: some View {
        VStack(spacing: 0) {
            switch shell.mobileHomeTab {
            case .overview:
                IOSOverviewDashboardView(
                    shell: shell,
                    compact: true,
                    onSelectBlock: onSelectBlock,
                    onSwitchToProjects: {
                        withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                            shell.mobileHomeTab = .projects
                        }
                    }
                )
            case .files:
                RemoteFilesView(
                    initialPath: shell.filesInitialPath,
                    onOpenTerminalAtPath: { path in
                        Task {
                            if await model.launchTerminal(cwd: path), let bid = model.selectedBlock {
                                shell.mobileHomeTab = .projects
                                onSelectBlock(bid)
                            }
                        }
                    },
                    onClose: { shell.mobileHomeTab = .projects }
                )
            case .browser:
                EmbeddedBrowserView(
                    initialURL: shell.browserInitialURL,
                    onClose: { shell.mobileHomeTab = .projects }
                )
            case .projects:
                projectsTabBody
            }
        }
        .background(LuminousGlassBackdrop(ignoresSafeArea: true))
        .alert("置顶项目目录", isPresented: $showPinAlert) {
            TextField("/path/to/project", text: $pinPathText)
            Button("取消", role: .cancel) {}
            Button("添加") {
                model.pinProject(hostID: hostStore.activeHostID ?? model.host?.hostID ?? "local", path: pinPathText)
                shell.sidebarMode = .project
            }
        }
    }

    private var projectsTabBody: some View {
        VStack(spacing: 0) {
            // Top Liquid Glass Bar: Logo + [项目 | 总览] + Refresh + New Terminal
            KoreGlassContainer(spacing: 8) {
                HStack(spacing: 10) {
                    KoreLogoMark(size: 24)

                    HStack(spacing: 2) {
                        homeSegment(.projects, title: "项目", icon: "terminal", showDot: false)
                        homeSegment(.overview, title: "总览", icon: "square.grid.2x2", showDot: needsAttention || doneSomewhere)
                        homeSegment(.files, title: "文件", icon: "folder", showDot: false)
                        homeSegment(.browser, title: "浏览", icon: "globe", showDot: false)
                    }
                    .padding(3)
                    .background(Color.primary.opacity(colorScheme == .dark ? 0.08 : 0.06), in: Capsule())

                    Spacer(minLength: 4)

                    Button {
                        Task {
                            refreshing = true
                            await model.refresh()
                            refreshing = false
                        }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(theme.primaryText)
                            .frame(width: 34, height: 34)
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .koreGlassSurface(.interactive(), in: Circle())
                    .disabled(refreshing)

                    Button {
                        shell.newTerminalDefaultCwd = nil
                        shell.showNewTerminalSheet = true
                    } label: {
                        Image(systemName: "plus")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundStyle(theme.primaryText)
                            .frame(width: 34, height: 34)
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .koreGlassSurface(.interactive(), in: Circle())
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
            }

            // Search + [工作区 | 活动 | 项目] Controls
            VStack(spacing: 10) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 14))
                        .foregroundStyle(theme.tertiaryText)
                    TextField("搜索项目或工作区…", text: $searchText)
                        .font(.system(size: 15))
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    if !searchText.isEmpty {
                        Button { searchText = "" } label: {
                            Image(systemName: "xmark.circle.fill")
                                .foregroundStyle(theme.tertiaryText)
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 14)
                .frame(height: 38)
                .koreGlassSurface(.regular, in: Capsule())

                HStack(spacing: 8) {
                    KoreGlassContainer(spacing: 2) {
                        HStack(spacing: 2) {
                            modePill(.workspace, label: "工作区", badge: false)
                            modePill(.activity, label: "活动", badge: needsAttention)
                            modePill(.project, label: "项目", badge: false)
                        }
                        .padding(3)
                        .background(Color.primary.opacity(colorScheme == .dark ? 0.08 : 0.06), in: Capsule())
                    }
                    Spacer()
                    Button {
                        pinPathText = "~"
                        showPinAlert = true
                    } label: {
                        Image(systemName: "folder.badge.plus")
                            .font(.system(size: 14, weight: .medium))
                            .foregroundStyle(theme.secondaryText)
                            .frame(width: 32, height: 32)
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .koreGlassSurface(.interactive(), in: Circle())
                }
            }
            .padding(.horizontal, 16)
            .padding(.bottom, 10)

            // Main scrollable cards
            ScrollView {
                IOSWebGlassListContent(
                    shell: shell,
                    searchText: searchText,
                    selectedBlockID: shell.activeBlockID,
                    compactCards: true,
                    onSelectBlock: onSelectBlock,
                    onNewInPath: { path in
                        shell.newTerminalDefaultCwd = path
                        shell.showNewTerminalSheet = true
                    }
                )
                .padding(.horizontal, 16)
                .padding(.bottom, 20)
            }
            .koreScrollEdgeSoft(.vertical)

            // Bottom Liquid Glass Footer: ⚙ 设置 + 主机 + Live RTT Health Pill
            IOSWebGlassFooterBar(
                onOpenSettings: onOpenSettings,
                onOpenConnect: onOpenConnect
            )
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
    }

    private func homeSegment(_ tab: IOSSceneShellState.HomeTab, title: String, icon: String, showDot: Bool) -> some View {
        let active = shell.mobileHomeTab == tab
        return Button {
            withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                shell.mobileHomeTab = tab
            }
        } label: {
            HStack(spacing: 5) {
                Image(systemName: icon)
                    .font(.system(size: 12, weight: .semibold))
                Text(title)
                    .font(.system(size: 13, weight: active ? .semibold : .medium))
                if showDot {
                    Circle()
                        .fill(needsAttention ? Color.orange : Color.green)
                        .frame(width: 6, height: 6)
                }
            }
            .padding(.horizontal, 11)
            .frame(height: 28)
            .foregroundStyle(active ? theme.primaryText : theme.secondaryText)
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .koreGlassSurface(active ? .regular : .identity, in: Capsule())
        .koreGlassID("ios-home-\(title)", in: homeNS)
    }

    private func modePill(_ mode: IOSSceneShellState.SidebarMode, label: String, badge: Bool) -> some View {
        let active = shell.sidebarMode == mode
        return Button {
            withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                shell.sidebarMode = mode
            }
        } label: {
            HStack(spacing: 4) {
                Text(label)
                    .font(.system(size: 12.5, weight: active ? .semibold : .medium))
                if badge {
                    Circle().fill(Color.orange).frame(width: 5, height: 5)
                }
            }
            .padding(.horizontal, 11)
            .frame(height: 26)
            .foregroundStyle(active ? theme.primaryText : theme.secondaryText)
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .koreGlassSurface(active ? .regular : .identity, in: Capsule())
        .koreGlassID("ios-mode-\(mode.rawValue)", in: modeNS)
    }
}

// MARK: - 4. iPad Sidebar & iPhone Slide-Over Drawer (`264pt` Web-style Liquid Glass Sidebar)

struct IOSWebGlassSidebarView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @ObservedObject private var hostStore = IOSHostStore.shared
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme

    let selectedBlockID: String?
    var isDrawer: Bool = false
    let onSelectBlock: (String) -> Void
    let onOpenSettings: () -> Void
    let onOpenConnect: () -> Void
    var onCollapse: (() -> Void)? = nil

    @State private var searchText = ""
    @State private var showPinAlert = false
    @State private var pinPathText = "~"
    @Namespace private var modeNS

    private var needsAttention: Bool {
        model.allPaneIDs.contains { bid in
            let st = IOSActivityState(block: model.block(bid), pane: model.terminalPanes[bid])
            return st == .blocked || st == .error
        }
    }

    private var doneSomewhere: Bool {
        model.allPaneIDs.contains { bid in
            IOSActivityState(block: model.block(bid), pane: model.terminalPanes[bid]) == .done
        }
    }

    private var sidebarBg: Color {
        colorScheme == .dark
            ? Color(koreHex: KorePalette.sidebarDark)
            : Color(koreHex: KorePalette.sidebarLight)
    }

    var body: some View {
        VStack(spacing: 0) {
            // Header Row: ServerProfileMenu capsule + Collapse button
            KoreGlassContainer(spacing: 6) {
                HStack(spacing: 6) {
                    Menu {
                        if hostStore.hosts.isEmpty {
                            Text("暂无已保存服务器")
                        } else {
                            ForEach(hostStore.hosts) { profile in
                                Button {
                                    Task {
                                        IOSAppLifecycleCoordinator.shared.markUserConnecting()
                                        await hostStore.connect(model, to: profile)
                                    }
                                } label: {
                                    HStack {
                                        Text(profile.label)
                                        if hostStore.activeHostID == profile.id {
                                            Image(systemName: "checkmark")
                                        }
                                    }
                                }
                            }
                        }
                        Divider()
                        Button {
                            onOpenConnect()
                        } label: {
                            Label("连接或配对主机…", systemImage: "plus")
                        }
                    } label: {
                        HStack(spacing: 6) {
                            KoreLogoMark(size: 16)
                            Text("kore")
                                .font(.system(size: 13.5, weight: .semibold, design: .monospaced))
                                .foregroundStyle(theme.primaryText)
                            Text(hostStore.activeHost?.label ?? model.friendlyHostLabel(for: nil) ?? IOSBlockPresentation.hostDisplayName(model.host))
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(theme.secondaryText)
                                .lineLimit(1)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(Color.primary.opacity(0.08), in: Capsule())
                            Image(systemName: "chevron.down")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundStyle(theme.secondaryText)
                        }
                        .padding(.horizontal, 9)
                        .frame(height: 32)
                        .contentShape(Capsule())
                    }
                    .koreGlassSurface(.interactive(), in: Capsule())

                    Spacer(minLength: 4)

                    if let onCollapse {
                        Button(action: onCollapse) {
                            Image(systemName: isDrawer ? "xmark" : "sidebar.leading")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(theme.secondaryText)
                                .frame(width: 30, height: 30)
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .koreGlassSurface(.interactive(), in: Circle())
                    }
                }
                .padding(.horizontal, 10)
                .padding(.top, 10)
                .padding(.bottom, 8)
            }

            // Search + ⌘K + New Terminal (+)
            KoreGlassContainer(spacing: 6) {
                HStack(spacing: 6) {
                    HStack(spacing: 6) {
                        Image(systemName: "magnifyingglass")
                            .font(.system(size: 12))
                            .foregroundStyle(theme.tertiaryText)
                        TextField("搜索项目或工作区…", text: $searchText)
                            .font(.system(size: 12.5))
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        if !searchText.isEmpty {
                            Button { searchText = "" } label: {
                                Image(systemName: "xmark.circle.fill")
                                    .font(.system(size: 12))
                                    .foregroundStyle(theme.tertiaryText)
                            }
                            .buttonStyle(.plain)
                        } else if !isDrawer {
                            Button {
                                withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                                    shell.showCommandPalette = true
                                }
                            } label: {
                                Text("⌘K")
                                    .font(.system(size: 10, weight: .medium, design: .monospaced))
                                    .foregroundStyle(theme.secondaryText)
                                    .padding(.horizontal, 6)
                                    .frame(height: 19)
                                    .background(Color.primary.opacity(0.08), in: Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .padding(.horizontal, 10)
                    .frame(height: 32)
                    .koreGlassSurface(.regular, in: Capsule())

                    Button {
                        shell.newTerminalDefaultCwd = nil
                        shell.showNewTerminalSheet = true
                    } label: {
                        Image(systemName: "plus")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(theme.primaryText)
                            .frame(width: 32, height: 32)
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .koreGlassSurface(.interactive(), in: Circle())
                    .disabled(!model.connected)
                }
                .padding(.horizontal, 10)
                .padding(.bottom, 7)
            }

            // Compact Top Navigation Strip: 总览 · 文件 · 浏览器 (calm non-glass controls)
            let isOverview = isDrawer ? (shell.mobileHomeTab == .overview && shell.navigationPath.isEmpty) : (shell.mainView == .overview)
            let isFiles = isDrawer ? (shell.mobileHomeTab == .files && shell.navigationPath.isEmpty) : (shell.mainView == .files)
            let isBrowser = isDrawer ? (shell.mobileHomeTab == .browser && shell.navigationPath.isEmpty) : (shell.mainView == .browser)
            HStack(spacing: 4) {
                sidebarNavButton(title: "总览", symbol: "square.grid.2x2", active: isOverview, alertDot: needsAttention ? .orange : (doneSomewhere ? .green : nil)) {
                    withAnimation(.easeOut(duration: 0.16)) {
                        if isDrawer {
                            shell.mobileHomeTab = .overview
                            shell.navigationPath.removeAll()
                            shell.showMobileDrawer = false
                        } else {
                            shell.mainView = (shell.mainView == .overview) ? .workspace : .overview
                        }
                    }
                }
                sidebarNavButton(title: "文件", symbol: "folder", active: isFiles, alertDot: nil) {
                    let cwd = selectedBlockID.flatMap { IOSBlockPresentation.abbreviatedCwd(model.block($0)) }
                    if isFiles && !isDrawer {
                        shell.mainView = .workspace
                    } else {
                        shell.openFiles(path: cwd)
                    }
                }
                .disabled(!model.connected)
                sidebarNavButton(title: "浏览器", symbol: "globe", active: isBrowser, alertDot: nil) {
                    if isBrowser && !isDrawer {
                        shell.mainView = .workspace
                    } else {
                        shell.openBrowser()
                    }
                }
                .disabled(!model.connected)
            }
            .padding(.horizontal, 10)
            .padding(.bottom, 7)

            // [工作区 | 活动 | 项目] + Pin Project
            HStack(spacing: 6) {
                KoreGlassContainer(spacing: 2) {
                    HStack(spacing: 2) {
                        sidebarModePill(.workspace, title: "工作区", badge: false)
                        sidebarModePill(.activity, title: "活动", badge: needsAttention)
                        sidebarModePill(.project, title: "项目", badge: false)
                    }
                    .padding(2)
                    .background(Color.primary.opacity(colorScheme == .dark ? 0.08 : 0.06), in: Capsule())
                }
                Spacer(minLength: 2)
                Button {
                    pinPathText = "~"
                    showPinAlert = true
                } label: {
                    Image(systemName: "folder.badge.plus")
                        .font(.system(size: 12))
                        .foregroundStyle(theme.secondaryText)
                        .frame(width: 26, height: 26)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 10)
            .padding(.bottom, 6)

            // Scrollable List
            ScrollView {
                IOSWebGlassListContent(
                    shell: shell,
                    searchText: searchText,
                    selectedBlockID: selectedBlockID,
                    compactCards: false,
                    onSelectBlock: { bid in
                        shell.mainView = .workspace
                        onSelectBlock(bid)
                    },
                    onNewInPath: { path in
                        shell.newTerminalDefaultCwd = path
                        shell.showNewTerminalSheet = true
                    }
                )
                .padding(.horizontal, 10)
                .padding(.bottom, 16)
            }
            .koreScrollEdgeSoft(.vertical)

            // Bottom Footer
            IOSWebGlassFooterBar(
                onOpenSettings: onOpenSettings,
                onOpenConnect: onOpenConnect
            )
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
        }
        .background(sidebarBg.ignoresSafeArea())
        .alert("置顶项目目录", isPresented: $showPinAlert) {
            TextField("/path/to/project", text: $pinPathText)
            Button("取消", role: .cancel) {}
            Button("添加") {
                model.pinProject(hostID: hostStore.activeHostID ?? model.host?.hostID ?? "local", path: pinPathText)
                shell.sidebarMode = .project
            }
        }
    }

    private func sidebarNavButton(
        title: String,
        symbol: String,
        active: Bool,
        alertDot: Color?,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 4) {
                Image(systemName: symbol)
                    .font(.system(size: 11.5, weight: active ? .semibold : .medium))
                    .foregroundStyle(active ? Color.accentColor : theme.secondaryText)
                Text(title)
                    .font(.system(size: 12, weight: active ? .semibold : .medium))
                    .foregroundStyle(active ? theme.primaryText : theme.secondaryText)
                    .lineLimit(1)
                if let alertDot {
                    Circle().fill(alertDot).frame(width: 5, height: 5)
                }
            }
            .frame(maxWidth: .infinity)
            .frame(height: 30)
            .background(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(active ? ShellColors.selectedRow(colorScheme) : ShellColors.chromeControl(colorScheme))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(active ? ShellColors.selectedRowBorder(colorScheme) : Color.clear, lineWidth: 0.5)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
    }

    private func sidebarModePill(_ mode: IOSSceneShellState.SidebarMode, title: String, badge: Bool) -> some View {
        let active = shell.sidebarMode == mode
        return Button {
            withAnimation(.easeOut(duration: 0.16)) {
                shell.sidebarMode = mode
            }
        } label: {
            HStack(spacing: 4) {
                Text(title)
                    .font(.system(size: 11.5, weight: active ? .semibold : .medium))
                if badge {
                    Circle().fill(Color.orange).frame(width: 5, height: 5)
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 24)
            .foregroundStyle(active ? theme.primaryText : theme.secondaryText)
            .background(Capsule().fill(active ? ShellColors.selectedRow(colorScheme) : Color.clear))
            .overlay(Capsule().strokeBorder(active ? ShellColors.selectedRowBorder(colorScheme) : Color.clear, lineWidth: 0.5))
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
    }
}

// MARK: - 5. Shared Workspace / Activity / Project List Content for iOS & iPadOS

private struct IOSWebGlassListContent: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @ObservedObject private var unreadTracker = IOSUnreadTracker.shared
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme

    let searchText: String
    let selectedBlockID: String?
    let compactCards: Bool
    let onSelectBlock: (String) -> Void
    let onNewInPath: (String) -> Void

    @State private var collapsedKeys: Set<String> = []

    private var query: String {
        searchText.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }

    var body: some View {
        LazyVStack(alignment: .leading, spacing: 10) {
            if !model.connected {
                Text("未连接到服务器")
                    .font(.system(size: 13))
                    .foregroundStyle(theme.tertiaryText)
                    .padding(.vertical, 20)
            } else {
                switch shell.sidebarMode {
                case .workspace:
                    workspaceSections
                case .activity:
                    activitySections
                case .project:
                    projectSections
                }
            }
        }
    }

    @ViewBuilder
    private var workspaceSections: some View {
        let sessions = model.sessions.compactMap { sid -> (String, [KoreTabRef])? in
            let tabs = model.tabs(in: sid).filter { matchesSearch($0) }
            if tabs.isEmpty && !query.isEmpty { return nil }
            return (sid, tabs)
        }
        if sessions.isEmpty {
            emptyLabel(query.isEmpty ? "暂无会话" : "没有匹配的工作区")
        } else {
            ForEach(sessions, id: \.0) { sid, tabs in
                let key = "ws:\(sid)"
                let collapsed = collapsedKeys.contains(key)
                VStack(alignment: .leading, spacing: 6) {
                    sectionHeader(
                        title: IOSBlockPresentation.sessionTitle(sid, model: model),
                        count: tabs.count,
                        collapsed: collapsed,
                        onToggle: { toggle(key) },
                        onPlus: { Task { await model.newTab(in: sid) } }
                    )
                    if !collapsed {
                        VStack(spacing: compactCards ? 6 : 3) {
                            ForEach(tabs, id: \.self) { tab in
                                tabRowCard(tab: tab, twoLine: false)
                            }
                        }
                    }
                }
            }
        }
    }

    private enum ActivityBucket: String, CaseIterable {
        case attention = "需要处理"
        case working = "运行中"
        case done = "已完成"
        case idle = "空闲"

        var tint: Color {
            switch self {
            case .attention: return .orange
            case .working: return Color(koreHex: KorePalette.accent)
            case .done: return .green
            case .idle: return .secondary
            }
        }
    }

    @ViewBuilder
    private var activitySections: some View {
        let items: [(KoreTabRef, ActivityBucket)] = model.tabOrder.filter(matchesSearch).map { tab in
            let rep = model.representativeBlock(of: tab)
            let st = rep.flatMap { IOSActivityState(block: model.block($0), pane: model.terminalPanes[$0]) } ?? .idle
            let bucket: ActivityBucket = switch st {
            case .blocked, .error: .attention
            case .working: .working
            case .done: .done
            case .idle: .idle
            }
            return (tab, bucket)
        }
        let populated = ActivityBucket.allCases.filter { b in items.contains { $0.1 == b } }
        if populated.isEmpty {
            emptyLabel("暂无活动会话")
        } else {
            ForEach(populated, id: \.self) { b in
                let rows = items.filter { $0.1 == b }.map(\.0)
                let key = "act:\(b.rawValue)"
                let collapsed = collapsedKeys.contains(key)
                VStack(alignment: .leading, spacing: 6) {
                    sectionHeader(title: b.rawValue, count: rows.count, dot: b.tint, collapsed: collapsed, onToggle: { toggle(key) }, onPlus: nil)
                    if !collapsed {
                        VStack(spacing: 6) {
                            ForEach(rows, id: \.self) { tab in
                                tabRowCard(tab: tab, twoLine: true)
                            }
                        }
                    }
                }
            }
        }
    }

    @ViewBuilder
    private var projectSections: some View {
        let grouped = buildProjectGroups()
        if grouped.isEmpty {
            emptyLabel("暂无项目目录")
        } else {
            ForEach(grouped, id: \.path) { group in
                let key = "proj:\(group.path)"
                let collapsed = collapsedKeys.contains(key)
                VStack(alignment: .leading, spacing: 6) {
                    sectionHeader(
                        title: group.title,
                        count: group.tabs.count,
                        icon: "folder",
                        collapsed: collapsed,
                        onToggle: { toggle(key) },
                        onPlus: { onNewInPath(group.path) }
                    )
                    if !collapsed {
                        if group.tabs.isEmpty {
                            Button { onNewInPath(group.path) } label: {
                                HStack(spacing: 6) {
                                    Image(systemName: "plus.circle")
                                    Text("在 \(group.path) 启动终端")
                                        .lineLimit(1)
                                }
                                .font(.system(size: 12.5))
                                .foregroundStyle(theme.secondaryText)
                                .padding(.horizontal, 12)
                                .padding(.vertical, 8)
                            }
                            .buttonStyle(.plain)
                        } else {
                            VStack(spacing: compactCards ? 6 : 3) {
                                ForEach(group.tabs, id: \.self) { tab in
                                    tabRowCard(tab: tab, twoLine: false)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    private func buildProjectGroups() -> [(path: String, title: String, tabs: [KoreTabRef])] {
        var order: [String] = []
        var map: [String: [KoreTabRef]] = [:]
        var aliases: [String: String] = [:]

        for pin in model.pinnedProjects {
            aliases[pin.path] = pin.displayName
            if map[pin.path] == nil {
                order.append(pin.path)
                map[pin.path] = []
            }
        }
        for tab in model.tabOrder where matchesSearch(tab) {
            let rep = model.representativeBlock(of: tab).flatMap(model.block)
            let path = model.normalizeProjectPath(IOSBlockPresentation.abbreviatedCwd(rep) ?? "~")
            if map[path] == nil {
                order.append(path)
                map[path] = []
            }
            map[path, default: []].append(tab)
        }
        return order.map { path in
            let title = aliases[path] ?? (path == "~" ? "~" : ((path as NSString).lastPathComponent.isEmpty ? path : (path as NSString).lastPathComponent))
            return (path, title, map[path] ?? [])
        }
    }

    private func matchesSearch(_ tab: KoreTabRef) -> Bool {
        guard !query.isEmpty else { return true }
        let title = IOSBlockPresentation.tabTitle(tab, model: model)
        let session = IOSBlockPresentation.sessionTitle(tab.sessionID, model: model)
        let cwd = model.representativeBlock(of: tab).flatMap { IOSBlockPresentation.abbreviatedCwd(model.block($0)) } ?? ""
        return "\(title) \(session) \(cwd)".lowercased().contains(query)
    }

    private func sectionHeader(title: String, count: Int, icon: String? = nil, dot: Color? = nil, collapsed: Bool, onToggle: @escaping () -> Void, onPlus: (() -> Void)?) -> some View {
        HStack(spacing: 6) {
            Button(action: onToggle) {
                HStack(spacing: 6) {
                    if let dot { Circle().fill(dot).frame(width: 6, height: 6) }
                    if let icon { Image(systemName: icon).font(.system(size: 11.5)).foregroundStyle(theme.secondaryText) }
                    Text(title)
                        .font(.system(size: compactCards ? 13 : 12, weight: .semibold))
                        .foregroundStyle(theme.secondaryText)
                        .lineLimit(1)
                    Text("\(count)")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(theme.tertiaryText)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(theme.tertiaryText)
                        .rotationEffect(.degrees(collapsed ? -90 : 0))
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            Spacer()

            if let onPlus {
                Button(action: onPlus) {
                    Image(systemName: "plus")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(theme.secondaryText)
                        .frame(width: 24, height: 24)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 4)
    }

    private func tabRowCard(tab: KoreTabRef, twoLine: Bool) -> some View {
        let paneID = model.representativeBlock(of: tab) ?? tab.windowID
        let block = model.block(paneID)
        let pane = model.terminalPanes[paneID]
        let kind = IOSProgramKind(block: block)
        let state = IOSActivityState(block: block, pane: pane)
        let title = IOSBlockPresentation.tabTitle(tab, model: model)
        let cwd = IOSBlockPresentation.abbreviatedCwd(block)
        let paneCount = model.window(tab)?.blockIDs.count ?? 1
        let isSelected = !compactCards && model.tab(containing: selectedBlockID ?? model.selectedBlock) == tab
        let hasUnread = unreadTracker.hasUnreadAttention(block: block, pane: pane)

        return Button {
            if let block { unreadTracker.markViewed(block: block) }
            onSelectBlock(paneID)
        } label: {
            HStack(spacing: 10) {
                IOSTabIconView(
                    kind: kind,
                    paneCount: paneCount,
                    size: compactCards ? 30 : 24,
                    cornerRadius: 7,
                    hasUnreadDot: hasUnread,
                    haloColor: colorScheme == .dark ? Color(koreHex: KorePalette.cardDark) : .white
                )

                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.system(size: compactCards ? 14.5 : 13, weight: (isSelected || hasUnread) ? .semibold : .medium))
                        .foregroundStyle(theme.primaryText)
                        .lineLimit(1)
                    if twoLine || compactCards {
                        let sub = [
                            IOSBlockPresentation.sessionTitle(tab.sessionID, model: model),
                            cwd ?? ""
                        ].filter { !$0.isEmpty }.joined(separator: " · ")
                        if !sub.isEmpty {
                            Text(sub)
                                .font(.system(size: 11.5))
                                .foregroundStyle(theme.secondaryText)
                                .lineLimit(1)
                        }
                    }
                }

                Spacer(minLength: 4)

                if let state, state != .idle {
                    IOSActivityStatusBadge(state: state)
                }

                if compactCards {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(theme.tertiaryText)
                }
            }
            .padding(.horizontal, compactCards ? 12 : 9)
            .padding(.vertical, compactCards ? 10 : 7)
            .background(
                RoundedRectangle(cornerRadius: compactCards ? 14 : 10, style: .continuous)
                    .fill(
                        isSelected
                            ? ShellColors.selectedRow(colorScheme)
                            : (compactCards ? ShellColors.cardSurface(colorScheme) : Color.clear)
                    )
            )
            .overlay(
                RoundedRectangle(cornerRadius: compactCards ? 14 : 10, style: .continuous)
                    .strokeBorder(
                        isSelected ? Color.accentColor.opacity(0.5) : (compactCards ? ShellColors.cardBorder(colorScheme) : Color.clear),
                        lineWidth: isSelected ? 1.0 : 0.5
                    )
            )
            .contentShape(RoundedRectangle(cornerRadius: compactCards ? 14 : 10, style: .continuous))
        }
        .buttonStyle(.plain)
        .contextMenu {
            Button {
                shell.openShare(sessionID: tab.sessionID, blockID: paneID, title: title)
            } label: {
                Label("分享会话链接…", systemImage: "square.and.arrow.up")
            }
            Divider()
            Button {
                Task { await model.split(block: paneID, direction: "right") }
            } label: {
                Label("向右分屏", systemImage: "rectangle.split.2x1")
            }
            Button {
                Task { await model.split(block: paneID, direction: "down") }
            } label: {
                Label("向下分屏", systemImage: "rectangle.split.1x2")
            }
            Button(role: .destructive) {
                Task { await model.closeTab(tab) }
            } label: {
                Label("关闭标签页", systemImage: "xmark")
            }
        }
    }

    private func toggle(_ key: String) {
        withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
            if collapsedKeys.contains(key) { collapsedKeys.remove(key) } else { collapsedKeys.insert(key) }
        }
    }

    private func emptyLabel(_ text: String) -> some View {
        Text(text)
            .font(.system(size: 13))
            .foregroundStyle(theme.tertiaryText)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 28)
    }
}

// MARK: - 6. iOS & iPadOS Overview Dashboard View

struct IOSOverviewDashboardView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @ObservedObject private var hostStore = IOSHostStore.shared
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme

    let compact: Bool
    let onSelectBlock: (String) -> Void
    var onSwitchToProjects: (() -> Void)? = nil

    enum StatusFilter: String, CaseIterable, Identifiable {
        case all = "全部"
        case attention = "等待处理"
        case working = "运行中"
        case done = "已完成"
        case idle = "空闲"
        var id: String { rawValue }
    }

    @State private var statusFilter: StatusFilter = .all
    @State private var refreshing = false
    @Namespace private var homeNS

    private struct CardItem: Identifiable {
        let id: String
        let tab: KoreTabRef
        let paneID: String
        let block: KorePaneInfo?
        let title: String
        let sessionLabel: String
        let cwd: String?
        let state: IOSActivityState
        let paneCount: Int
    }

    private var allItems: [CardItem] {
        model.tabOrder.compactMap { tab in
            guard let paneID = model.representativeBlock(of: tab) else { return nil }
            let block = model.block(paneID)
            let state = IOSActivityState(block: block, pane: model.terminalPanes[paneID]) ?? .idle
            return CardItem(
                id: "\(tab.sessionID)::\(tab.windowID)",
                tab: tab,
                paneID: paneID,
                block: block,
                title: IOSBlockPresentation.tabTitle(tab, model: model),
                sessionLabel: IOSBlockPresentation.sessionTitle(tab.sessionID, model: model),
                cwd: IOSBlockPresentation.abbreviatedCwd(block),
                state: state,
                paneCount: model.window(tab)?.blockIDs.count ?? 1
            )
        }
    }

    private func matches(_ item: CardItem, filter: StatusFilter) -> Bool {
        switch filter {
        case .all: return true
        case .attention: return item.state == .blocked || item.state == .error
        case .working: return item.state == .working
        case .done: return item.state == .done
        case .idle: return item.state == .idle
        }
    }

    private var filteredItems: [CardItem] {
        allItems.filter { matches($0, filter: statusFilter) }
            .sorted { $0.state < $1.state }
    }

    var body: some View {
        VStack(spacing: 0) {
            if compact {
                compactHeader
            } else {
                desktopHeader
            }

            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    // Live `/api/v2/sysinfo` Host Telemetry Card
                    LiveWorkspaceTelemetryCard(
                        layoutMode: compact ? .compact : .wide,
                        onNewTerminal: {
                            shell.newTerminalDefaultCwd = nil
                            shell.showNewTerminalSheet = true
                        }
                    )

                    statusFilterStrip

                    if filteredItems.isEmpty {
                        VStack(spacing: 10) {
                            Image(systemName: "terminal")
                                .font(.system(size: 30, weight: .light))
                                .foregroundStyle(theme.tertiaryText)
                            Text(statusFilter == .all ? "还没有运行中的会话" : "没有符合筛选的会话")
                                .font(.system(size: 14, weight: .semibold))
                            Button("新建终端") {
                                shell.newTerminalDefaultCwd = nil
                                shell.showNewTerminalSheet = true
                            }
                            .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 44)
                        .background(ShellColors.cardSurface(colorScheme), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 16, style: .continuous)
                                .strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
                        )
                    } else if compact {
                        LazyVStack(spacing: 10) {
                            ForEach(filteredItems) { item in
                                overviewCard(item)
                            }
                        }
                    } else {
                        LazyVGrid(
                            columns: [GridItem(.adaptive(minimum: 250, maximum: 400), spacing: 12)],
                            spacing: 12
                        ) {
                            ForEach(filteredItems) { item in
                                overviewCard(item)
                            }
                        }
                    }
                }
                .padding(.horizontal, 16)
                .padding(.top, 8)
                .padding(.bottom, 24)
            }
            .koreScrollEdgeSoft(.vertical)
        }
    }

    private var compactHeader: some View {
        KoreGlassContainer(spacing: 8) {
            HStack(spacing: 10) {
                KoreLogoMark(size: 24)
                HStack(spacing: 2) {
                    Button {
                        onSwitchToProjects?()
                    } label: {
                        HStack(spacing: 5) {
                            Image(systemName: "folder").font(.system(size: 12, weight: .semibold))
                            Text("项目").font(.system(size: 13, weight: .medium))
                        }
                        .padding(.horizontal, 11)
                        .frame(height: 28)
                        .foregroundStyle(theme.secondaryText)
                    }
                    .buttonStyle(.plain)

                    HStack(spacing: 5) {
                        Image(systemName: "square.grid.2x2").font(.system(size: 12, weight: .semibold))
                        Text("总览").font(.system(size: 13, weight: .semibold))
                    }
                    .padding(.horizontal, 11)
                    .frame(height: 28)
                    .foregroundStyle(theme.primaryText)
                    .koreGlassSurface(.regular, in: Capsule())
                    .koreGlassID("ios-ov-active", in: homeNS)
                }
                .padding(3)
                .background(Color.primary.opacity(colorScheme == .dark ? 0.08 : 0.06), in: Capsule())

                Spacer()

                Button {
                    Task {
                        refreshing = true
                        await model.refresh()
                        refreshing = false
                    }
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 14, weight: .semibold))
                        .frame(width: 34, height: 34)
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Circle())

                Button {
                    shell.newTerminalDefaultCwd = nil
                    shell.showNewTerminalSheet = true
                } label: {
                    Image(systemName: "plus")
                        .font(.system(size: 15, weight: .semibold))
                        .frame(width: 34, height: 34)
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Circle())
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
    }

    private var desktopHeader: some View {
        KoreGlassContainer(spacing: 8) {
            HStack(spacing: 10) {
                if !shell.sidebarVisible {
                    Button {
                        shell.toggleSidebar()
                    } label: {
                        Image(systemName: "sidebar.left")
                            .font(.system(size: 14, weight: .medium))
                            .frame(width: 34, height: 34)
                    }
                    .buttonStyle(.plain)
                    .koreGlassSurface(.interactive(), in: Circle())
                }

                HStack(spacing: 6) {
                    Image(systemName: "square.grid.2x2")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Color.accentColor)
                    Text("总览")
                        .font(.system(size: 17, weight: .semibold))
                }

                Spacer()

                Button {
                    Task {
                        refreshing = true
                        await model.refresh()
                        refreshing = false
                    }
                } label: {
                    Label("刷新", systemImage: "arrow.clockwise")
                        .font(.system(size: 13, weight: .medium))
                        .padding(.horizontal, 10)
                        .frame(height: 32)
                }
                .koreGlassButton()

                Button {
                    shell.newTerminalDefaultCwd = nil
                    shell.showNewTerminalSheet = true
                } label: {
                    Label("新建终端", systemImage: "plus")
                        .font(.system(size: 13, weight: .semibold))
                        .padding(.horizontal, 12)
                        .frame(height: 32)
                }
                .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)
            }
            .padding(.horizontal, 16)
            .padding(.top, 12)
            .padding(.bottom, 6)
        }
    }

    private var statusFilterStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(StatusFilter.allCases) { f in
                    let active = statusFilter == f
                    let cnt = allItems.filter { matches($0, filter: f) }.count
                    Button {
                        withAnimation(.easeOut(duration: 0.16)) {
                            statusFilter = active && f != .all ? .all : f
                        }
                    } label: {
                        HStack(spacing: 5) {
                            Text(f.rawValue)
                                .font(.system(size: 12.5, weight: active ? .semibold : .medium))
                            Text("\(cnt)")
                                .font(.system(size: 11.5, design: .monospaced))
                                .foregroundStyle(active ? theme.primaryText : theme.tertiaryText)
                                .monospacedDigit()
                        }
                        .foregroundStyle(active ? theme.primaryText : theme.secondaryText)
                        .padding(.horizontal, 12)
                        .frame(height: 30)
                        .background(
                            Capsule().fill(active ? Color.accentColor.opacity(colorScheme == .dark ? 0.20 : 0.14) : ShellColors.chromeControl(colorScheme))
                        )
                        .overlay(
                            Capsule().strokeBorder(active ? Color.accentColor.opacity(0.38) : ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
                        )
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }

    private func overviewCard(_ item: CardItem) -> some View {
        let kind = IOSProgramKind(block: item.block)
        return Button {
            shell.mainView = .workspace
            onSelectBlock(item.paneID)
        } label: {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 10) {
                    let brand = KoreAgentBrand(block: item.block)
                    if brand != .shell {
                        ZStack {
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .fill(brand.brandColor.opacity(colorScheme == .dark ? 0.22 : 0.14))
                            KoreAgentBrandIcon(brand: brand, size: 17)
                        }
                        .frame(width: 30, height: 30)
                    } else {
                        IOSTabIconView(kind: kind, paneCount: item.paneCount, size: 30, cornerRadius: 8)
                    }
                    VStack(alignment: .leading, spacing: 2) {
                        Text(item.title)
                            .font(.system(size: 14.5, weight: .semibold))
                            .foregroundStyle(theme.primaryText)
                            .lineLimit(1)
                        Text(item.sessionLabel)
                            .font(.system(size: 12))
                            .foregroundStyle(theme.secondaryText)
                            .lineLimit(1)
                    }
                    Spacer(minLength: 4)
                    if item.state != .idle {
                        IOSActivityStatusBadge(state: item.state)
                    }
                }

                HStack {
                    if let cwd = item.cwd {
                        Label(cwd, systemImage: "folder")
                            .font(.system(size: 11.5, design: .monospaced))
                            .foregroundStyle(theme.secondaryText)
                            .lineLimit(1)
                    }
                    Spacer()
                    if item.paneCount > 1 {
                        Text("\(item.paneCount) 窗格")
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(theme.tertiaryText)
                    }
                }
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(ShellColors.cardSurface(colorScheme), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
            )
            .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
        .buttonStyle(.plain)
    }
}

// MARK: - 7. Shared Liquid Glass Footer, Undo Banner & Inline Find Bar

struct IOSWebGlassFooterBar: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.koreTheme) private var theme

    let onOpenSettings: () -> Void
    let onOpenConnect: () -> Void

    private var health: (color: Color, label: String) {
        if !model.connected { return (.red, "未连接") }
        switch model.terminalState {
        case .open:
            if let rtt = model.terminalRTTms { return (.green, "已连接 · \(rtt)ms") }
            return (.green, "已连接")
        case .connecting, .reconnecting:
            return (.orange, "重连中…")
        case .failed:
            return (.red, "流已断开")
        case .idle:
            return (.green, "已连接")
        }
    }

    var body: some View {
        KoreGlassContainer(spacing: 6) {
            HStack(spacing: 6) {
                Button(action: onOpenSettings) {
                    HStack(spacing: 5) {
                        Image(systemName: "gearshape")
                            .font(.system(size: 13))
                        Text("设置")
                            .font(.system(size: 12.5, weight: .medium))
                    }
                    .foregroundStyle(theme.primaryText)
                    .padding(.horizontal, 11)
                    .frame(height: 32)
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Capsule())

                Button(action: onOpenConnect) {
                    Image(systemName: "server.rack")
                        .font(.system(size: 13))
                        .foregroundStyle(theme.primaryText)
                        .frame(width: 32, height: 32)
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Circle())

                Spacer(minLength: 4)

                Button(action: onOpenSettings) {
                    HStack(spacing: 5) {
                        Circle()
                            .fill(health.color)
                            .frame(width: 7, height: 7)
                        Text(health.label)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(theme.secondaryText)
                            .lineLimit(1)
                            .monospacedDigit()
                    }
                    .padding(.horizontal, 10)
                    .frame(height: 30)
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: Capsule())
            }
        }
    }
}

struct IOSUndoCloseBanner: View {
    @EnvironmentObject private var model: WorkspaceModel
    let banner: KoreUndoCloseBanner

    var body: some View {
        HStack(spacing: 10) {
            Text("已关闭「\(banner.label)」")
                .font(.system(size: 12.5))
                .foregroundStyle(.white)
                .lineLimit(1)

            Button {
                Task { _ = await model.undoClose() }
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "arrow.uturn.backward")
                        .font(.system(size: 11, weight: .semibold))
                    Text("撤销")
                        .font(.system(size: 12, weight: .semibold))
                }
                .padding(.horizontal, 10)
                .frame(height: 26)
            }
            .koreGlassButton(tint: Color(koreHex: KorePalette.ctaFill), prominent: true)

            Button {
                model.dismissUndoBanner()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.white.opacity(0.75))
                    .frame(width: 24, height: 24)
            }
            .buttonStyle(.plain)
        }
        .padding(.leading, 14)
        .padding(.trailing, 8)
        .padding(.vertical, 7)
        .koreGlassSurface(.regular, in: Capsule())
        .environment(\.colorScheme, .dark)
        .shadow(color: .black.opacity(0.28), radius: 14, y: 5)
    }
}

struct IOSInlineFindBar: View {
    @EnvironmentObject private var model: WorkspaceModel
    @ObservedObject var shell: IOSSceneShellState
    @FocusState private var focused: Bool

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 13))
                .foregroundStyle(.white.opacity(0.7))

            TextField("在终端中查找…", text: $shell.findQuery)
                .font(.system(size: 13.5))
                .foregroundStyle(.white)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .focused($focused)
                .onChange(of: shell.findQuery) { _, _ in
                    shell.refreshFindMatches(in: model, jumpToLatest: true)
                }
                .onSubmit { shell.findNext(in: model) }

            if !shell.findQuery.isEmpty {
                let countText: String = {
                    if shell.findMatches.isEmpty { return "0" }
                    return "\((shell.findCurrentIndex ?? 0) + 1)/\(shell.findMatches.count)"
                }()
                Text(countText)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.75))
                    .monospacedDigit()
            }

            Button { shell.findPrevious(in: model) } label: {
                Image(systemName: "chevron.up")
                    .font(.system(size: 12, weight: .semibold))
                    .frame(width: 26, height: 26)
            }
            .buttonStyle(.plain)
            .foregroundStyle(.white)

            Button { shell.findNext(in: model) } label: {
                Image(systemName: "chevron.down")
                    .font(.system(size: 12, weight: .semibold))
                    .frame(width: 26, height: 26)
            }
            .buttonStyle(.plain)
            .foregroundStyle(.white)

            Button {
                shell.closeFind()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 12, weight: .semibold))
                    .frame(width: 26, height: 26)
            }
            .buttonStyle(.plain)
            .foregroundStyle(.white.opacity(0.8))
        }
        .padding(.horizontal, 12)
        .frame(height: 36)
        .koreGlassSurface(.regular, in: Capsule())
        .environment(\.colorScheme, .dark)
        .onAppear { focused = true }
    }
}
#endif
