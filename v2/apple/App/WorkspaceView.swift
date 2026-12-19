import SwiftUI
import KoreProtocol
import KoreTerminalCore

struct WorkspaceView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @State private var showConnection = false
    var body: some View {
        NavigationSplitView {
            Sidebar(showConnection: $showConnection)
                .navigationTitle("Kore")
                .toolbar { ToolbarItem { Button { showConnection = true } label: { Image(systemName: "network") }.help("连接服务器") } }
        } detail: {
            VStack(spacing: 0) {
                if let error = model.error {
                    HStack { Image(systemName: "exclamationmark.triangle"); Text(error); Spacer(); Button("关闭") { model.error = nil } }
                        .font(.caption).padding(10).background(.orange.opacity(0.15))
                }
                if model.connected, case .failed(let message) = model.terminalState, model.terminalShouldRetry {
                    HStack { Image(systemName: "wifi.exclamationmark"); Text("终端流已断开：\(message)"); Spacer(); Button("重连") { model.reconnectTerminal() } }
                        .font(.caption).padding(10).background(.red.opacity(0.15))
                } else if model.connected, case .reconnecting = model.terminalState {
                    HStack { Image(systemName: "arrow.triangle.2.circlepath"); Text("终端流正在重连…"); Spacer() }
                        .font(.caption).padding(10).background(.orange.opacity(0.15))
                }
                if !model.connected {
                    ContentUnavailableView("连接 Kore", systemImage: "server.rack", description: Text("输入 Kore v2 服务地址后查看主机与会话。"))
                        .overlay(alignment: .bottom) { Button("连接服务器") { showConnection = true }.padding(.bottom, 40) }
                } else if model.sessionBlocks.isEmpty {
                    ContentUnavailableView("没有会话", systemImage: "terminal", description: Text("服务器没有可显示的终端。"))
                } else {
                    WorkspaceContent()
                }
            }.navigationTitle(model.selectedSession ?? "工作区")
                .toolbar {
                    ToolbarItem { Button { Task { await model.refresh() } } label: { Image(systemName: "arrow.clockwise") }.disabled(!model.connected || model.busy).help("刷新") }
                }
        }
        .sheet(isPresented: $showConnection) { ConnectionView() }
        // Rex's wording (BlockUI.TerminalContentView, UnsafePasteAlert).
        .alert("Paste Unsafe Text?", isPresented: Binding(
            get: { model.unsafePaste != nil },
            set: { if !$0 { model.unsafePaste = nil } }
        )) {
            Button("Paste", role: .destructive) { model.confirmUnsafePaste() }
            Button("Cancel", role: .cancel) { model.unsafePaste = nil }
        } message: {
            Text("This paste could run commands before you can review them. Paste it anyway?")
        }
        .frame(minWidth: 320, minHeight: 400)
    }
}

struct Sidebar: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Binding var showConnection: Bool
    var body: some View {
        List {
            Section("主机") {
                if let host = model.host {
                    Label { VStack(alignment: .leading) { Text(host.label.isEmpty ? host.hostname : host.label); Text(host.online ? "在线" : "离线").font(.caption).foregroundStyle(.secondary) } } icon: { Image(systemName: "server.rack").foregroundStyle(host.online ? .green : .secondary) }
                } else { Button("连接服务器") { showConnection = true } }
            }
            Section("会话") {
                ForEach(model.sessions, id: \.self) { session in
                    Button { model.select(session: session) } label: {
                        HStack { Image(systemName: "rectangle.stack"); Text(session).lineLimit(1); Spacer(); Text("\(model.blocks.filter { $0.sessionID == session }.count)").font(.caption).foregroundStyle(.secondary) }
                            .contentShape(Rectangle())
                    }.buttonStyle(.plain).listRowBackground(model.selectedSession == session ? Color.accentColor.opacity(0.2) : Color.clear)
                }
                if model.connected && model.sessions.isEmpty { Text("暂无会话").foregroundStyle(.secondary) }
            }
        }.listStyle(.sidebar)
    }
}

struct WorkspaceContent: View {
    @EnvironmentObject private var model: WorkspaceModel
    var body: some View {
        VStack(spacing: 0) {
            HStack {
                VStack(alignment: .leading, spacing: 2) { Text(model.selectedSession ?? "会话").font(.headline); Text("实时终端流 · 本地选择").font(.caption).foregroundStyle(.secondary) }
                Spacer()
                TerminalStatusLabel()
                if let zoomed = model.effectiveZoomedBlock, !zoomed.isEmpty {
                    Button { Task { await model.zoom(block: zoomed) } } label: {
                        Label("已放大", systemImage: "arrow.up.left.and.arrow.down.right")
                    }
                    .help("退出服务器端 pane 放大")
                }
                if let prompt = model.pendingPrompt {
                    Button {
                        model.pendingPrompt = nil
                    } label: {
                        Label(prompt.title, systemImage: "bell.badge")
                    }
                    .help(prompt.message)
                }
                if let url = model.lastOpenURL {
                    Button {
                        model.openURL(url)
                    } label: {
                        Label("打开链接", systemImage: "safari")
                    }
                    .help(url.absoluteString)
                }
                Button { model.localZoom.toggle() } label: { Image(systemName: model.localZoom ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right") }.help("在本地放大或恢复选中 pane")
            }.padding(12)
            Divider()
            if let notification = model.terminalNotifications.first {
                HStack(spacing: 6) {
                    Image(systemName: "bell")
                    Text(notification.title.isEmpty ? notification.body : "\(notification.title)：\(notification.body)")
                        .lineLimit(1)
                    Spacer()
                    Button("清除") { model.dismissNotification(notification) }
                        .buttonStyle(.borderless)
                }
                .font(.caption)
                .padding(.horizontal, 12)
                .padding(.vertical, 5)
                .background(.yellow.opacity(0.14))
            }
            if let zoomed = model.effectiveZoomedBlock,
              model.block(zoomed)?.sessionID == model.selectedSession {
                PaneView(id: zoomed)
            } else if model.localZoom, let id = model.selectedBlock {
                PaneView(id: id)
            } else if let root = model.effectiveLayoutTree?.root, containsSessionBlock(root) {
                LayoutView(node: root, session: model.selectedSession ?? "")
            } else {
                ScrollView { LazyVStack(spacing: 1) { ForEach(model.sessionBlocks, id: \.id) { block in PaneView(id: block.id).frame(minHeight: 220) } } }
            }
            if !model.undoCloseEntries.isEmpty {
                Divider()
                ScrollView(.horizontal) {
                    HStack(spacing: 8) {
                        Label("可恢复的关闭", systemImage: "arrow.uturn.backward")
                            .font(.caption).foregroundStyle(.secondary)
                        ForEach(model.undoCloseEntries, id: \.undoID) { entry in
                            Button {
                                Task { await model.restoreUndoClose(entry) }
                            } label: {
                                Label(entry.label.isEmpty ? entry.name : entry.label, systemImage: "arrow.uturn.backward")
                            }
                            .buttonStyle(.borderless)
                            .help("恢复已关闭的终端")
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                }
            }
        }
    }
    private func containsSessionBlock(_ node: KoreLayoutNode) -> Bool {
        switch node {
        case .leaf(let id): return model.block(id)?.sessionID == model.selectedSession
        case .split(_, _, _, let a, let b): return containsSessionBlock(a) || containsSessionBlock(b)
        case .unknown: return false
        }
    }
}

struct LayoutView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let node: KoreLayoutNode
    let session: String
    var body: some View {
        switch node {
        case .leaf(let id):
            if model.block(id)?.sessionID == session { PaneView(id: id) }
        case let .split(_, direction, ratio, a, b):
            if hasBlock(a) && hasBlock(b) {
                GeometryReader { geometry in
                    if direction == "row" {
                        HStack(spacing: 1) { LayoutView(node: a, session: session).frame(width: max(0, (geometry.size.width - 1) * CGFloat(min(max(ratio, 0.1), 0.9)))); LayoutView(node: b, session: session) }.background(.secondary.opacity(0.3))
                    } else if direction == "col" {
                        VStack(spacing: 1) { LayoutView(node: a, session: session).frame(height: max(0, (geometry.size.height - 1) * CGFloat(min(max(ratio, 0.1), 0.9)))); LayoutView(node: b, session: session) }.background(.secondary.opacity(0.3))
                    } else { ContentUnavailableView("未知分屏方向", systemImage: "questionmark.square", description: Text(direction)) }
                }
            } else if hasBlock(a) { LayoutView(node: a, session: session) }
            else if hasBlock(b) { LayoutView(node: b, session: session) }
        case .unknown(let type, _): ContentUnavailableView("未知布局", systemImage: "questionmark.square", description: Text(type))
        }
    }
    private func hasBlock(_ node: KoreLayoutNode) -> Bool {
        switch node {
        case .leaf(let id): return model.block(id)?.sessionID == session
        case .split(_, _, _, let a, let b): return hasBlock(a) || hasBlock(b)
        case .unknown: return false
        }
    }
}

struct PaneView: View {
    @EnvironmentObject private var model: WorkspaceModel
    let id: String
    @State private var splitDirection: String?
    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "terminal").foregroundStyle(.secondary)
                Text(model.block(id)?.title.nonEmpty ?? model.block(id)?.name ?? id).lineLimit(1).font(.callout.weight(.medium))
                Spacer(minLength: 4)
                Text(model.block(id)?.status ?? "未知").font(.caption).foregroundStyle(.secondary)
                Menu {
                    Button("向右分屏") { splitDirection = "right" }
                    Button("向下分屏") { splitDirection = "down" }
                    Divider()
                    Button(model.effectiveZoomedBlock == id ? "退出放大" : "放大 pane") { Task { await model.zoom(block: id) } }
                    Button("关闭 pane", role: .destructive) { Task { await model.closeBlock(id) } }
                } label: { Image(systemName: "ellipsis") }.menuStyle(.borderlessButton).fixedSize().disabled(model.busy).help("分屏控制")
            }.padding(.horizontal, 10).frame(height: 36).background(model.selectedBlock == id ? Color.accentColor.opacity(0.16) : Color.secondary.opacity(0.08))
                .contentShape(Rectangle()).onTapGesture { model.select(block: id) }
            Divider()
            VStack(spacing: 8) {
                if let pane = model.terminalPanes[id] {
                    TerminalMetadataBar(pane: pane)
                }
                Group {
                    if KoreTerminalStreamController.usesEngine {
                        TerminalMetalPaneView(id: id)
                    } else {
                        // No libghostty-vt slice (x86_64 iOS simulator).
                        TerminalViewportView(
                            pane: model.terminalPane(for: id),
                            isActive: model.selectedBlock == id,
                            onInput: { bytes in model.sendTerminalInput(blockID: id, bytes: bytes) },
                            onResize: { cols, rows in model.reportTerminalSize(blockID: id, cols: cols, rows: rows) },
                            onLoadScrollback: { model.loadScrollback(blockID: id) }
                        )
                    }
                }
                .frame(minHeight: 160)
                HStack(spacing: 8) {
                    ForEach(Self.quickKeys, id: \.title) { key in
                        Button(key.title) { model.sendTerminalKey(blockID: id, key.event) }
                            .buttonStyle(.borderless)
                            .font(.caption.monospaced())
                            .padding(.horizontal, 6)
                            .padding(.vertical, 3)
                            .background(.quaternary, in: RoundedRectangle(cornerRadius: 5))
                    }
                }
                .padding(.horizontal, 8)
                HStack {
                    if let cwd = model.block(id)?.cwd, !cwd.isEmpty { Label(cwd, systemImage: "folder").lineLimit(1) }
                    Spacer()
                    Label("\(model.terminalPanes[id]?.viewport.cols ?? 0)x\(model.terminalPanes[id]?.viewport.rows ?? 0)", systemImage: "rectangle.grid.1x2")
                }
                .font(.caption2).foregroundStyle(.tertiary).padding(.horizontal, 8).padding(.bottom, 4)
            }.frame(maxWidth: .infinity, maxHeight: .infinity)
                .contentShape(Rectangle()).onTapGesture { model.select(block: id) }
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
        .confirmationDialog("创建分屏", isPresented: Binding(get: { splitDirection != nil }, set: { if !$0 { splitDirection = nil } }), titleVisibility: .visible) {
            Button("创建新终端并分屏") {
                if let direction = splitDirection { Task { await model.split(block: id, direction: direction) } }
                splitDirection = nil
            }
            Button("取消", role: .cancel) { splitDirection = nil }
        } message: { Text("这会在服务器创建终端并修改共享布局。") }
    }

    /// Esc, Tab, Ctrl-Q and Ctrl-C, encoded like the keyboard's keys so
    /// kitty-mode programs get the same sequences.
    private static let quickKeys: [(title: String, event: KoreKeyEvent)] = [
        ("Esc", KoreKeyEvent(key: .escape)),
        ("Tab", KoreKeyEvent(key: .tab)),
        ("⌃Q", KoreKeyEvent(key: .q, modifiers: .control, text: "q")),
        ("⌃C", KoreKeyEvent(key: .c, modifiers: .control, text: "c")),
    ]
}

private struct TerminalMetadataBar: View {
    let pane: KoreTerminalPaneState

    var body: some View {
        HStack(spacing: 8) {
            if !pane.viewport.title.isEmpty {
                Label(pane.viewport.title, systemImage: "text.cursor")
                    .lineLimit(1)
            }
            if !pane.viewport.cwd.isEmpty {
                Label(pane.viewport.cwd, systemImage: "folder")
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            if pane.programStatus.activity != "idle" {
                Label(pane.programStatus.activity, systemImage: "bolt.horizontal")
                    .labelStyle(.titleAndIcon)
            }
            if let progressState = pane.progress.state {
                Text("\(progressState.rawValue) \(pane.progress.progress)")
            }
            if let prompt = pane.lastSemanticPrompt, prompt.kind == .commandEnd, prompt.hasExitCode {
                Text(prompt.exitCode == 0 ? "退出码 0" : "退出码 \(prompt.exitCode)")
                    .foregroundStyle(prompt.exitCode == 0 ? Color.secondary : Color.red)
            }
        }
        .font(.caption2)
        .foregroundStyle(.tertiary)
        .padding(.horizontal, 8)
        .padding(.top, 4)
    }
}

struct TerminalStatusLabel: View {
    @EnvironmentObject private var model: WorkspaceModel

    var body: some View {
        HStack(spacing: 5) {
            Circle()
                .fill(color)
                .frame(width: 7, height: 7)
            Text(label)
                .font(.caption)
                .foregroundStyle(.secondary)
            if let rtt = model.terminalRTTms {
                Text("\(rtt) ms")
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
            }
        }
        .padding(.horizontal, 7)
        .padding(.vertical, 3)
        .background(.thinMaterial, in: Capsule())
        .help("终端 WebSocket 状态")
    }

    private var label: String {
        switch model.terminalState {
        case .idle: return "未连接"
        case .connecting: return "连接中"
        case .open: return "终端流在线"
        case .reconnecting: return "重连中"
        case .failed: return "连接失败"
        }
    }

    private var color: Color {
        switch model.terminalState {
        case .open: return .green
        case .connecting, .reconnecting: return .orange
        case .failed: return .red
        case .idle: return .secondary
        }
    }
}

struct ConnectionView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.dismiss) private var dismiss
    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("连接 Kore v2").font(.title2.bold())
            TextField("https://主机:端口", text: $model.address).textFieldStyle(.roundedBorder).autocorrectionDisabled()
            SecureField("Bearer Token（可选）", text: $model.token).textFieldStyle(.roundedBorder)
            Text("仅在本次运行中保留 Token。HTTP 连接未经加密，建议使用 HTTPS 或可信网络。应用不会自动接入终端。") .font(.caption).foregroundStyle(.secondary)
            if let error = model.error { Text(error).font(.caption).foregroundStyle(.red) }
            HStack {
                if model.connected { Button("断开连接") { model.disconnect(); dismiss() } }
                Spacer(); Button("取消") { dismiss() }
                Button("连接") { Task { await model.connect(); if model.connected && model.error == nil { dismiss() } } }.disabled(model.busy || model.address.isEmpty).keyboardShortcut(.defaultAction)
            }
        }.padding(24).frame(minWidth: 320, idealWidth: 460)
    }
}
private extension String { var nonEmpty: String? { isEmpty ? nil : self } }
