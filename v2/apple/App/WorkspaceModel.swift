import Foundation
import Combine
import SwiftUI
import KoreProtocol
import KoreTerminalCore
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

struct KoreUnsafePaste: Identifiable, Equatable {
    let id = UUID()
    let blockID: String
    let text: String
}

struct KoreUIPrompt: Identifiable, Equatable {
    let id: String
    var title: String
    var message: String
    var kind: String
}

/// What the shell shows for one placed block: where it is in the v2.1
/// object model, its label, and what its terminal reports (OSC title and
/// working directory, program status).
struct KorePaneInfo: Equatable {
    let id: String
    let sessionID: String
    let windowID: String
    let layerKind: KoreLayerKind
    /// The block's label; `isCustomLabel` says whether a person set it.
    let label: String
    let isCustomLabel: Bool
    let flavor: String
    /// OSC 0/2 title and OSC 7 directory from the terminal stream.
    let title: String
    let cwd: String
    /// `program_status` activity, nil when the program reported none.
    let activity: String?
    let reachable: Bool
}

/// A tab row: one window of a session (Rex: Session → Tab).
struct KoreTabRef: Hashable {
    let sessionID: String
    let windowID: String
}

@MainActor
final class WorkspaceModel: ObservableObject {
    @Published var address = ""
    @Published var token = ""
    /// The certificate or SPKI pin of an HTTPS host with a self-signed
    /// certificate (`KoreTLSPin`); nil trusts the system's CAs.
    var tlsPin: KoreTLSPin?
    @Published var host: KoreHost?
    /// `session.list`, in the server's order.
    @Published private(set) var sessionList: [KoreSessionSummary] = []
    /// `session.view` per session; the highest revision seen wins.
    @Published private(set) var views: [String: KoreSessionView] = [:]
    @Published var selectedSession: String?
    @Published var selectedBlock: String?
    @Published var error: String?
    @Published var busy = false
    @Published var connected = false
    @Published private(set) var terminalState: KoreTerminalStreamController.State = .idle
    @Published private(set) var terminalPanes: [String: KoreTerminalPaneState] = [:]
    @Published private(set) var terminalRTTms: Int?
    @Published private(set) var terminalShouldRetry = false
    @Published var pendingPrompt: KoreUIPrompt?
    /// A paste waiting for the person's go-ahead ("Paste Unsafe Text?").
    @Published var unsafePaste: KoreUnsafePaste?
    @Published private(set) var lastOpenURL: URL?
    @Published private(set) var terminalNotifications: [KoreTerminalNotification] = []
    /// Saved hosts (`KoreHostStore`; tokens in the Keychain), see
    /// `WorkspaceModel+Hosts.swift`.
    @Published var hosts: [KoreHostProfile] = []
    /// The saved host the connection belongs to; nil for a typed address
    /// or a launch-flag connection.
    @Published var activeHostID: String?
    /// The saved host a connection is being opened to.
    @Published var connectingHostID: String?
    /// Why the last connection to each saved host failed.
    @Published var hostErrors: [String: String] = [:]
    /// A server certificate the system doesn't trust, waiting for the
    /// person's decision (first use of an unpinned HTTPS host).
    @Published var trustPrompt: KoreTrustPrompt?
    /// What the last `connect()` found about an untrusted certificate.
    var lastUntrustedCertificate: KoreTLSPin?
    let hostStore: KoreHostStore
    #if os(macOS)
    var sshTunnel: KoreSSHTunnel?
    #endif
    private var api: KoreObjectAPI?
    private var resources: KoreResources?
    private var terminalStream: KoreTerminalStreamController?
    // Identity: each terminal stream controller gets a fresh client
    // identity (see `startTerminalStream`). The controller reuses it across
    // its own reconnects and keeps `client_seq` counting per block, so
    // retries dedup. The daemon's input dedup cache is keyed by
    // (client_id, block) and keeps up to 512 seqs for 5 minutes; a new
    // controller starts its counters at 1, so it must never reuse an
    // identity an earlier controller used, or its first keystrokes would be
    // dropped as duplicates.
    #if os(macOS)
    static let clientKind = "macos"
    #else
    static let clientKind = "ios"
    #endif
    /// Set by a manual disconnect so launch-time auto-connect does not
    /// reconnect behind the user's back.
    static var autoConnectUsed = false
    /// Last size each pane's view reported, kept for blocks that are not
    /// tracked yet; pruned to the blocks that exist.
    private var terminalSizes: [String: (cols: Int, rows: Int)] = [:]
    #if os(iOS)
    /// Visible pane views claiming PTY size reporting for each block, so
    /// releasing a hidden pane in one iPad scene never drops another
    /// visible scene's size.
    private var visibleSizeReporters: [String: Set<UUID>] = [:]
    #endif
    private var terminalObservers: [AnyCancellable] = []
    private var generation = 0
    /// Sessions whose view is being read, and those to read again after.
    private var viewReads: Set<String> = []
    private var viewRereads: Set<String> = []
    private var pollTask: Task<Void, Never>?
    /// How often views are read again when no event says so: changes made
    /// while the event stream is down still arrive.
    static let pollInterval: TimeInterval = 5

    init(hostStore: KoreHostStore? = nil) {
        let hostStore = hostStore ?? Self.makeHostStore()
        self.hostStore = hostStore
        hosts = hostStore.list()
    }

    /// The app's store. `-KoreHostStoreSuite NAME` keeps hosts in another
    /// defaults suite and Keychain service, for tests.
    nonisolated static func makeHostStore(arguments: [String] = ProcessInfo.processInfo.arguments) -> KoreHostStore {
        if let index = arguments.firstIndex(of: "-KoreHostStoreSuite"), index + 1 < arguments.count,
           let defaults = UserDefaults(suiteName: arguments[index + 1]) {
            return KoreHostStore(defaults: defaults, keychainService: "com.kore.hosts.tokens." + arguments[index + 1])
        }
        return KoreHostStore()
    }

    // MARK: Object model

    /// Session IDs in sidebar order.
    var sessions: [String] { sessionList.map(\.sessionID) }

    func view(_ session: String?) -> KoreSessionView? { session.flatMap { views[$0] } }

    func sessionLabel(_ session: String) -> String {
        views[session]?.label.nonEmptyLabel ?? sessionList.first { $0.sessionID == session }?.label.nonEmptyLabel ?? session
    }

    /// The window the shell draws: the selected session's active window.
    var selectedWindow: KoreWindowView? { view(selectedSession)?.activeWindow }

    /// The windows of a session, in tab order.
    func windows(in session: String) -> [KoreWindowView] { views[session]?.windows ?? [] }

    /// Every tab in sidebar order, for `client.tab.next` and `.goto`.
    var tabOrder: [KoreTabRef] {
        sessions.flatMap { session in windows(in: session).map { KoreTabRef(sessionID: session, windowID: $0.windowID) } }
    }

    var selectedTab: KoreTabRef? {
        guard let session = selectedSession, let window = view(session)?.activeWindowID else { return nil }
        return KoreTabRef(sessionID: session, windowID: window)
    }

    func window(_ tab: KoreTabRef) -> KoreWindowView? {
        views[tab.sessionID]?.windows.first { $0.windowID == tab.windowID }
    }

    /// The zoomed pane of the shown window: the focused zoom, else the
    /// tiled zoom behind a focused floating layer.
    var effectiveZoomedBlock: String? {
        guard let window = selectedWindow else { return nil }
        return window.zoomedBlockID ?? window.tiledZoomedBlockID
    }

    /// Panes in the shown window, every layer.
    var selectedWindowPaneCount: Int { selectedWindow?.blockIDs.count ?? 0 }

    func block(_ id: String) -> KorePaneInfo? {
        for (session, view) in views {
            for window in view.windows {
                for layer in window.layers {
                    guard let block = layer.blocks.first(where: { $0.blockID == id }) else { continue }
                    return info(block, session: session, window: window.windowID, layer: layer.kind)
                }
            }
        }
        return nil
    }

    private func info(_ block: KoreBlockView, session: String, window: String, layer: KoreLayerKind) -> KorePaneInfo {
        let pane = terminalPanes[block.blockID]
        let activity = pane?.programStatus.records.isEmpty == false ? pane?.programStatus.activity : nil
        return KorePaneInfo(id: block.blockID, sessionID: session, windowID: window, layerKind: layer,
                            label: block.label, isCustomLabel: !Self.isDefaultBlockLabel(block),
                            flavor: block.flavor, title: pane?.viewport.title ?? "", cwd: pane?.viewport.cwd ?? "",
                            activity: activity, reachable: block.isReachable)
    }

    /// A block's label starts as its flavor's short name ("shell"), and an
    /// empty set gives `Block 89abcdef` (PROTOCOL_V2.md, Entities and IDs).
    static func isDefaultBlockLabel(_ block: KoreBlockView) -> Bool {
        let short = block.flavor.split(separator: ".").last.map(String.init) ?? ""
        return block.label.isEmpty || block.label == short || block.label == KoreDefaultLabel.make("Block", block.blockID)
    }

    /// A window's label defaults to `Window 89abcdef` from its ID.
    static func isDefaultWindowLabel(_ window: KoreWindowView) -> Bool {
        window.label.isEmpty || window.label == KoreDefaultLabel.make("Window", window.windowID)
    }

    // MARK: Connection

    func connect() async {
        guard !busy else { return }
        guard let url = URL(string: address.trimmingCharacters(in: .whitespacesAndNewlines)),
              let endpoint = try? KoreEndpoint(baseURL: url, token: token,
                                               tlsPin: url.scheme?.lowercased() == "https" ? tlsPin : nil) else {
            error = "Enter a valid HTTP or HTTPS address."; return
        }
        tearDownConnection()
        let current = generation
        lastUntrustedCertificate = nil
        // Never send the token to a server reached via an HTTP redirect;
        // enforce the host's TLS pin, and note a certificate the system
        // refuses so the person can decide to trust it.
        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = 15
        let delegate = KoreConnectionSessionDelegate(pin: endpoint.tlsPin)
        let session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
        let http = KoreHTTPClient(endpoint: endpoint, session: session)
        let client = KoreObjectAPI(http: http)
        let resources = KoreResources(http: http)
        busy = true; error = nil
        do {
            let list = try await client.sessions()
            var read: [String: KoreSessionView] = [:]
            for summary in list {
                if let view = try? await client.view(session: summary.sessionID) { read[summary.sessionID] = view }
            }
            let newHost = try? await resources.host()
            guard generation == current else { return }
            host = newHost; sessionList = list; views = read
            api = client; self.resources = resources; connected = true
            reconcileSelection(synchronizeStream: false)
            startTerminalStream(endpoint: endpoint)
            startPolling()
        } catch {
            guard generation == current else { return }
            lastUntrustedCertificate = delegate.refusedCertificate
            self.error = lastUntrustedCertificate != nil
                ? (endpoint.tlsPin == nil
                    ? "\(url.host ?? "The server") presented a certificate this Mac doesn't trust."
                    : "\(url.host ?? "The server") sent a different certificate from the one you trusted.")
                : Self.message(error)
        }
        if generation == current { busy = false }
    }

    /// Connects at launch, for development and end-to-end checks:
    /// `-KoreAutoConnectURL http://127.0.0.1:18298 -KoreAutoConnectTokenFile
    /// /path/to/token`. See `KoreAutoConnect` for what is accepted. Runs at
    /// most once per process and never after a manual disconnect.
    func autoConnectFromLaunchArguments(_ arguments: [String] = ProcessInfo.processInfo.arguments) async {
        guard !Self.autoConnectUsed, !connected, !busy else { return }
        guard let request = KoreAutoConnect.parse(arguments: arguments) else {
            // No launch flags: the Mac reopens the host used last, as Rex
            // does. iOS keeps its own hosts (`IOSHostStore`) and reconnects
            // them itself.
            #if os(macOS)
            Self.autoConnectUsed = true
            if let host = KoreHostDirectory.launchHost(hosts) { await connect(toHost: host.id) }
            #endif
            return
        }
        Self.autoConnectUsed = true
        do {
            let token = try await KoreAutoConnect.readToken(at: request.tokenFile)
            address = request.url.absoluteString
            self.token = token
            tlsPin = nil
            await connect()
        } catch {
            self.error = "Couldn’t connect at launch: \(error.localizedDescription)"
        }
    }

    /// Reads the session list and every session's view again.
    func refresh() async {
        guard let api else { return }
        let current = generation
        do {
            let list = try await api.sessions()
            guard generation == current else { return }
            applySessionList(list)
            for session in list.map(\.sessionID) { await readView(session) }
        } catch {
            guard generation == current else { return }
            self.error = Self.message(error)
        }
    }

    func disconnect() {
        tearDownConnection()
        closeTunnel()
        activeHostID = nil; connectingHostID = nil; tlsPin = nil
        token = ""; error = nil
        Self.autoConnectUsed = true
    }

    /// Drops the current connection: its reads, event stream and terminal
    /// stream. The address, token and tunnel stay.
    func tearDownConnection() {
        generation += 1; api = nil; resources = nil; host = nil; sessionList = []; views = [:]
        pollTask?.cancel(); pollTask = nil
        terminalStream?.stop()
        terminalStream = nil
        terminalObservers.removeAll()
        terminalState = .idle
        terminalPanes = [:]
        terminalSizes = [:]
        #if os(iOS)
        visibleSizeReporters = [:]
        #endif
        terminalRTTms = nil
        terminalShouldRetry = false
        pendingPrompt = nil
        lastOpenURL = nil
        terminalNotifications = []
        selectedSession = nil; selectedBlock = nil; connected = false; busy = false
    }

    /// Reads `session.view` of `session`; one read per session at a time,
    /// and one more after it when asked again meanwhile. A lower revision
    /// than the one held is ignored (PROTOCOL_V2.md, `session_view_changed`).
    private func readView(_ session: String) async {
        guard let api else { return }
        guard !viewReads.contains(session) else { viewRereads.insert(session); return }
        viewReads.insert(session)
        let current = generation
        defer { if generation == current { viewReads.remove(session) } }
        repeat {
            viewRereads.remove(session)
            do {
                let view = try await api.view(session: session)
                guard generation == current else { return }
                apply(view)
            } catch KoreAPIError.server(status: 404, _) {
                guard generation == current else { return }
                views[session] = nil
                sessionList.removeAll { $0.sessionID == session }
                reconcileSelection()
                return
            } catch {
                return
            }
        } while viewRereads.contains(session) && generation == current
    }

    private func apply(_ view: KoreSessionView) {
        if let held = views[view.sessionID], held.revision > view.revision { return }
        if views[view.sessionID] != view { views[view.sessionID] = view }
        if let index = sessionList.firstIndex(where: { $0.sessionID == view.sessionID }),
           sessionList[index].label != view.label, !view.label.isEmpty {
            sessionList[index].label = view.label
        }
        reconcileSelection()
    }

    private func applySessionList(_ list: [KoreSessionSummary]) {
        guard list != sessionList else { return }
        sessionList = list
        let known = Set(list.map(\.sessionID))
        views = views.filter { known.contains($0.key) }
        reconcileSelection()
    }

    /// Events say what changed: re-read the views they touch and the
    /// session list when it moved.
    private func handle(_ events: [KoreControlEvent]) {
        var reread: Set<String> = []
        var listChanged = events.isEmpty
        for event in events {
            switch event.type {
            case "session_created", "session_destroyed", "session_moved":
                listChanged = true
                if let id = event.sessionID, event.type == "session_created" { reread.insert(id) }
            default:
                if event.affectsLayout, let id = event.sessionID { reread.insert(id) }
            }
        }
        if listChanged || !reread.isEmpty {
            Task { [weak self] in
                guard let self else { return }
                if listChanged, let list = try? await self.api?.sessions() { self.applySessionList(list) }
                let targets = listChanged ? Set(self.sessions) : reread
                for session in targets { await self.readView(session) }
            }
        }
    }

    private func startPolling() {
        pollTask?.cancel()
        let interval = Self.pollInterval
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: UInt64(interval * 1_000_000_000))
                guard !Task.isCancelled, let self, self.connected else { return }
                await self.refresh()
            }
        }
    }

    // MARK: Selection

    /// Shows `session` in the window, at its active window.
    func select(session: String) {
        selectedSession = session
        selectedBlock = view(session)?.activeWindow?.focusedBlockID
        synchronizeTerminalStream()
    }

    /// Shows tab `tab` and makes it the session's active window
    /// (`session.focus_window`: focus is shared session state).
    func select(tab: KoreTabRef) {
        selectedSession = tab.sessionID
        if var view = views[tab.sessionID], view.activeWindowID != tab.windowID {
            view.activeWindowID = tab.windowID
            views[tab.sessionID] = view
            mutate(tab.sessionID) { try await $0.focus(session: tab.sessionID, window: tab.windowID) }
        }
        selectedBlock = window(tab)?.focusedBlockID
        synchronizeTerminalStream()
    }

    /// Focuses pane `block` (`session.focus_block`), which also makes its
    /// window the active one.
    func select(block: String) {
        guard selectedBlock != block else { return }
        selectedBlock = block
        if let info = self.block(block) {
            selectedSession = info.sessionID
            if var view = views[info.sessionID] {
                view.activeWindowID = info.windowID
                if let index = view.windows.firstIndex(where: { $0.windowID == info.windowID }) {
                    view.windows[index].focusedBlockID = block
                }
                views[info.sessionID] = view
            }
            mutate(info.sessionID) { try await $0.focus(session: info.sessionID, block: block) }
        }
        synchronizeTerminalStream()
    }

    // MARK: Mutations (PROTOCOL_V2.md, `POST /api/v2/call/<method>`)

    /// Runs one call for `session`, shows its error, then reads the view.
    private func mutate(_ session: String?, refreshList: Bool = false,
                        _ body: @escaping (KoreObjectAPI) async throws -> Void) {
        guard let api else { return }
        let current = generation
        Task { [weak self] in
            do { try await body(api) } catch {
                guard let self, self.generation == current else { return }
                self.error = Self.message(error)
            }
            guard let self, self.generation == current else { return }
            if refreshList, let list = try? await api.sessions() { self.applySessionList(list) }
            if let session { await self.readView(session) }
        }
    }

    /// `pane.split`: a new shell beside `id`; Rex's right/left/down/up.
    func split(block id: String, direction: String) async {
        guard let api, let info = block(id) else { return }
        let (axis, side): (KoreSplitDirection, KoreSplitSide) = switch direction {
        case "left": (.horizontal, .before)
        case "down": (.vertical, .after)
        case "up": (.vertical, .before)
        default: (.horizontal, .after)
        }
        do {
            let created = try await api.newSplit(session: info.sessionID, anchor: id, direction: axis, side: side)
            await readView(info.sessionID)
            if let created { selectedBlock = created; synchronizeTerminalStream() }
        } catch {
            self.error = Self.message(error)
        }
    }

    func closeBlock(_ id: String) async {
        guard let api, let info = block(id) else { return }
        do {
            try await api.closeBlock(session: info.sessionID, block: id)
        } catch {
            self.error = Self.message(error)
        }
        await readView(info.sessionID)
    }

    /// `session.zoom_block`, toggling the pane's zoom.
    func zoom(block id: String?) async {
        guard let api, let id, let info = block(id) else { return }
        do {
            try await api.zoom(session: info.sessionID, block: id)
        } catch {
            self.error = Self.message(error)
        }
        await readView(info.sessionID)
    }

    /// `session.float_block`: Rex floats a pane in a centred layer.
    func float(block id: String) async {
        guard let api, let info = block(id) else { return }
        do {
            try await api.floatBlock(session: info.sessionID, block: id, bounds: KoreRect(x: 0.2, y: 0.15, w: 0.6, h: 0.65))
        } catch {
            self.error = Self.message(error)
        }
        await readView(info.sessionID)
    }

    /// Moves the divider of split `id` to `ratio` (the share of its first
    /// child) with `session.resize_pane`, naming a block on each side.
    @discardableResult
    func resizeSplit(id: String, ratio: Double) async -> Bool {
        guard let api, let session = selectedSession, let window = selectedWindow else { return false }
        for layer in window.layers {
            guard let root = layer.layout, let split = Self.split(id, in: root),
                  let before = split.before.blockIDs.last, let after = split.after.blockIDs.first else { continue }
            do {
                try await api.resizePane(session: session, direction: split.direction, before: before, after: after, ratio: ratio)
                await readView(session)
                return true
            } catch {
                self.error = Self.message(error)
                return false
            }
        }
        return false
    }

    static func split(_ id: String, in node: KoreViewLayoutNode) -> KoreViewSplit? {
        guard let split = node.split else { return nil }
        if split.splitID == id { return split }
        return self.split(id, in: split.before) ?? self.split(id, in: split.after)
    }

    /// `pane.move`: puts the block on the `direction` side of `target`.
    func moveBlock(_ id: String, beside target: String, direction: String) async {
        guard let api, let info = block(id) else { return }
        let (axis, side): (KoreSplitDirection, KoreSplitSide) = switch direction {
        case "left": (.horizontal, .before)
        case "up": (.vertical, .before)
        case "down": (.vertical, .after)
        default: (.horizontal, .after)
        }
        do {
            try await api.moveBlock(session: info.sessionID, block: id, anchor: target, direction: axis, side: side)
        } catch {
            self.error = Self.message(error)
        }
        await readView(info.sessionID)
    }

    /// New Tab: a window with one shell in `session` (the selected one).
    func newTab(in session: String? = nil) async {
        guard let api, let session = session ?? selectedSession ?? sessions.first else {
            await newSession(); return
        }
        do {
            try await api.newWindow(session: session)
            await readView(session)
            selectedSession = session
            selectedBlock = selectedWindow?.focusedBlockID
            synchronizeTerminalStream()
        } catch {
            self.error = Self.message(error)
        }
    }

    /// New Session: `session.create` with one shell, then shows it.
    func newSession() async {
        guard let api else { return }
        do {
            let id = try await api.createSession()
            if let list = try? await api.sessions() { applySessionList(list) }
            await readView(id)
            select(session: id)
        } catch {
            self.error = Self.message(error)
        }
    }

    func closeTab(_ tab: KoreTabRef) async {
        guard let api else { return }
        do {
            try await api.closeWindow(session: tab.sessionID, window: tab.windowID)
        } catch {
            self.error = Self.message(error)
        }
        await readView(tab.sessionID)
    }

    func closeSession(_ session: String) async {
        guard let api else { return }
        do {
            try await api.destroySession(session)
        } catch {
            self.error = Self.message(error)
        }
        if let list = try? await api.sessions() { applySessionList(list) }
    }

    /// Move Tab Up/Down: `session.move_window` one step.
    func moveTab(_ tab: KoreTabRef, by step: Int) {
        let ids = windows(in: tab.sessionID).map(\.windowID)
        guard let index = ids.firstIndex(of: tab.windowID) else { return }
        let target = index + step
        guard ids.indices.contains(target) else { return }
        // Before the window that will follow it; nil puts it last.
        let before: String? = step < 0 ? ids[target] : (target + 1 < ids.count ? ids[target + 1] : nil)
        mutate(tab.sessionID) { try await $0.moveWindow(session: tab.sessionID, window: tab.windowID, before: before) }
    }

    /// Move to Session: `session.transfer_window`.
    func moveTab(_ tab: KoreTabRef, to session: String) {
        mutate(tab.sessionID) { [weak self] api in
            try await api.transferWindow(session: tab.sessionID, window: tab.windowID, to: session)
            await self?.readView(session)
            self?.select(session: session)
        }
    }

    /// Move Session Up/Down: `session.move` one step.
    func moveSession(_ session: String, by step: Int) {
        let ids = sessions
        guard let index = ids.firstIndex(of: session), ids.indices.contains(index + step) else { return }
        let target = index + step
        let before: String? = step < 0 ? ids[target] : (target + 1 < ids.count ? ids[target + 1] : nil)
        mutate(nil, refreshList: true) { try await $0.moveSession(session, before: before) }
    }

    /// Rename Pane: `session.set_block_label`; empty restores the default.
    func renameBlock(_ id: String, title: String) async {
        guard let info = block(id) else { return }
        mutate(info.sessionID) { try await $0.setLabel(session: info.sessionID, block: id, label: title) }
    }

    /// Rename Tab: `session.set_window_label`; empty restores the default.
    func renameTab(_ tab: KoreTabRef, title: String) {
        mutate(tab.sessionID) { try await $0.setLabel(session: tab.sessionID, window: tab.windowID, label: title) }
    }

    /// Rename Session: `session.set_label`; empty restores the server's.
    func renameSession(_ session: String, title: String) {
        mutate(session, refreshList: true) { try await $0.setLabel(session: session, label: title) }
    }

    func sendTerminalInput(blockID: String, bytes: Data, sequenced: Bool = true) {
        terminalStream?.sendInput(blockID: blockID, bytes: bytes, sequenced: sequenced)
    }

    /// Encodes a key with the pane's terminal modes and the Option-as-Alt
    /// setting (`KoreOptionAsAlt`), then sends it.
    func sendTerminalKey(blockID: String, _ event: KoreKeyEvent) {
        terminalStream?.sendKey(blockID: blockID, event, optionAsAlt: KoreOptionAsAlt.effective())
    }

    /// Committed keyboard or input-method text, sent as typed.
    func sendTerminalText(blockID: String, _ text: String) {
        terminalStream?.sendTextInput(blockID: blockID, text)
    }

    /// Clipboard text, bracketed when the program asked for it. A paste
    /// that could run commands before it can be reviewed (a line break
    /// without bracketed paste, control characters, the bracketed-paste end
    /// marker) waits in `unsafePaste` for confirmation, as in Rex and Ghostty.
    func sendTerminalPaste(blockID: String, _ text: String) {
        guard let stream = terminalStream else { return }
        if stream.pasteNeedsConfirmation(blockID: blockID, text) {
            unsafePaste = KoreUnsafePaste(blockID: blockID, text: text)
            return
        }
        stream.sendPaste(blockID: blockID, text)
    }

    /// The person confirmed the unsafe paste.
    func confirmUnsafePaste() {
        guard let paste = unsafePaste else { return }
        unsafePaste = nil
        terminalStream?.sendPaste(blockID: paste.blockID, paste.text)
    }

    func terminalCursorCell(blockID: String) -> KoreGridPoint? {
        terminalStream?.cursorCell(blockID: blockID)
    }

    /// The keyboard hooks of a pane's input view.
    func terminalKeyboard(blockID id: String, onPreedit: @escaping (String, Int?) -> Void = { _, _ in }) -> TerminalKeyboardConfig {
        TerminalKeyboardConfig(
            optionAsAlt: { KoreOptionAsAlt.effective() },
            onKey: { [weak self] in self?.sendTerminalKey(blockID: id, $0) },
            onText: { [weak self] in self?.sendTerminalText(blockID: id, $0) },
            onPaste: { [weak self] in self?.sendTerminalPaste(blockID: id, $0) },
            cursorCell: { [weak self] in self?.terminalCursorCell(blockID: id) },
            gridColumns: { [weak self] in self?.terminalStream?.gridColumns(blockID: id) },
            onPreedit: { [weak self] text, caret in
                // Composition happens at the live cursor: a scrolled-back
                // view returns to the bottom, as terminals do on typing.
                if !text.isEmpty { self?.scrollTerminalToBottom(blockID: id) }
                onPreedit(text, caret)
            }
        )
    }

    func reportTerminalSize(blockID: String, cols: Int, rows: Int, force: Bool = false) {
        terminalSizes[blockID] = (cols, rows)
        terminalStream?.reportViewportSize(blockID: blockID, cols: cols, rows: rows, force: force)
    }

    #if os(iOS)
    func registerVisibleSizeReporter(_ token: UUID, for blockID: String) {
        visibleSizeReporters[blockID, default: []].insert(token)
    }

    func unregisterVisibleSizeReporter(_ token: UUID, for blockID: String) {
        guard var tokens = visibleSizeReporters[blockID] else { return }
        tokens.remove(token)
        if tokens.isEmpty {
            visibleSizeReporters.removeValue(forKey: blockID)
            releaseTerminalSize(blockID: blockID)
        } else {
            visibleSizeReporters[blockID] = tokens
        }
    }

    func releaseTerminalSize(blockID: String) {
        terminalSizes.removeValue(forKey: blockID)
        terminalStream?.releaseViewportSize(blockID: blockID)
    }
    #endif

    func loadScrollback(blockID: String, count: Int = 200) {
        terminalStream?.loadScrollback(blockID: blockID, count: count)
    }

    func scrollTerminal(blockID: String, lines: Int) {
        terminalStream?.scroll(blockID: blockID, lines: lines)
    }

    func scrollTerminalToBottom(blockID: String) {
        terminalStream?.scrollToBottom(blockID: blockID)
    }

    func beginTerminalSelection(blockID: String, at point: KoreGridPoint, rectangular: Bool,
                                granularity: KoreTerminalPaneRenderState.SelectionGranularity = .cell) {
        terminalStream?.beginSelection(blockID: blockID, at: point, rectangular: rectangular, granularity: granularity)
    }

    func selectAllTerminal(blockID: String) {
        terminalStream?.selectAll(blockID: blockID)
    }

    @discardableResult
    func autoscrollTerminalSelection(blockID: String, toward point: KoreGridPoint) -> Bool {
        terminalStream?.autoscrollSelection(blockID: blockID, toward: point) ?? false
    }

    func terminalReportsMouse(blockID: String) -> Bool {
        terminalStream?.reportsMouse(blockID: blockID) ?? false
    }

    @discardableResult
    func sendTerminalMouse(blockID: String, _ action: KoreMouseAction, button: KoreMouseButton?, cell: KoreGridPoint,
                           modifiers: KoreMouseModifiers, buttonsHeld: Bool) -> Bool {
        terminalStream?.sendMouse(blockID: blockID, action, button: button, cell: cell,
                                  modifiers: modifiers, buttonsHeld: buttonsHeld) ?? false
    }

    func terminalWheel(blockID: String, lines: Int, cell: KoreGridPoint, modifiers: KoreMouseModifiers) {
        terminalStream?.wheel(blockID: blockID, lines: lines, cell: cell, modifiers: modifiers)
    }

    func extendTerminalSelection(blockID: String, to point: KoreGridPoint) {
        terminalStream?.extendSelection(blockID: blockID, to: point)
    }

    func clearTerminalSelection(blockID: String) {
        terminalStream?.clearSelection(blockID: blockID)
    }

    func terminalCanScroll(blockID: String) -> Bool {
        terminalStream?.acceptsWheel(blockID: blockID) ?? false
    }

    func terminalSelectedText(blockID: String) -> String? {
        terminalStream?.selectedText(blockID: blockID)
    }

    func reconnectTerminal() {
        terminalStream?.restart()
    }

    func openURL(_ url: URL) {
        lastOpenURL = url
        #if canImport(UIKit)
        UIApplication.shared.open(url)
        #elseif canImport(AppKit)
        NSWorkspace.shared.open(url)
        #endif
    }

    func dismissNotification(_ notification: KoreTerminalNotification) {
        terminalNotifications.removeAll { $0.id == notification.id }
    }

    func terminalPane(for blockID: String) -> KoreTerminalPaneState? {
        terminalPanes[blockID]
    }

    /// The per-frame state (grid, selection) of a tracked engine pane. Not
    /// published here: only the pane's own view observes it.
    func terminalScreen(for blockID: String) -> KoreTerminalPaneScreen? {
        terminalStream?.screen(for: blockID)
    }

    private func startTerminalStream(endpoint: KoreEndpoint) {
        terminalStream?.stop()
        terminalObservers.removeAll()
        let config = URLSessionConfiguration.ephemeral
        config.waitsForConnectivity = false
        let session = URLSession(configuration: config, delegate: KoreConnectionSessionDelegate(pin: endpoint.tlsPin),
                                 delegateQueue: nil)
        let stream = KoreTerminalStreamController(endpoint: endpoint,
                                                  identity: KoreClientIdentity.process(kind: Self.clientKind),
                                                  clientKind: Self.clientKind, session: session,
                                                  frameScheduler: KoreDisplayFrameClock(),
                                                  readsLayoutTree: false)
        terminalStream = stream
        stream.onControlEvents = { [weak self, weak stream] events in
            guard let self, self.terminalStream === stream else { return }
            self.handle(events)
        }
        terminalObservers = [
            stream.$state.sink { [weak self, weak stream] state in
                guard self?.terminalStream === stream else { return }
                self?.terminalState = state
                if case .failed = state {
                    self?.terminalShouldRetry = true
                } else if case .open = state {
                    self?.terminalShouldRetry = false
                }
            },
            stream.$panes.sink { [weak self, weak stream] panes in
                guard let self, self.terminalStream === stream else { return }
                // Assigning a @Published value fires even when it is equal.
                if self.terminalPanes != panes { self.terminalPanes = panes }
                let merged = Array(panes.values
                    .flatMap(\.notifications)
                    .sorted { $0.date > $1.date }
                    .prefix(32))
                if self.terminalNotifications != merged { self.terminalNotifications = merged }
            },
            stream.$lastRTTms.sink { [weak self, weak stream] rtt in
                guard self?.terminalStream === stream else { return }
                self?.terminalRTTms = rtt
            }
        ]
        synchronizeTerminalStream()
        stream.start()
    }

    /// Tracks every pane of the shown window, every layer, so split and
    /// floating panes stay live while focus moves between them (Rex: all
    /// visible panes are live); panes of other windows are dropped. The
    /// selected pane gets the daemon's priority tier.
    private func synchronizeTerminalStream() {
        guard connected, let terminalStream else { return }
        let tracked = selectedWindow?.blockIDs ?? []
        let known = Set(views.values.flatMap { $0.windows.flatMap(\.blockIDs) })
        terminalSizes = terminalSizes.filter { known.contains($0.key) }
        #if os(iOS)
        visibleSizeReporters = visibleSizeReporters.filter { known.contains($0.key) }
        #endif
        terminalStream.setTrackedBlocks(tracked)
        for id in tracked {
            if let size = terminalSizes[id] { terminalStream.reportViewportSize(blockID: id, cols: size.cols, rows: size.rows) }
        }
        terminalStream.select(block: selectedBlock)
    }

    /// Keeps the selection on something that exists: the selected session,
    /// else the first; its active window's focused pane, else the first.
    /// The server's focus wins once its view arrives.
    private func reconcileSelection(synchronizeStream: Bool = true) {
        if !sessions.contains(selectedSession ?? "") {
            // A session with a window to show, as Rex opens on one.
            selectedSession = sessions.first { views[$0]?.activeWindow != nil } ?? sessions.first
        }
        let window = selectedWindow
        let ids = window?.blockIDs ?? []
        if let focused = window?.focusedBlockID, ids.contains(focused) {
            if selectedBlock != focused { selectedBlock = focused }
        } else if !ids.contains(selectedBlock ?? "") {
            selectedBlock = ids.first
        }
        if synchronizeStream { synchronizeTerminalStream() }
    }

    static func message(_ error: Error) -> String {
        if let api = error as? KoreAPIError {
            switch api {
            case .invalidResponse: return "The server sent a response Kore can't read."
            case let .server(status, message):
                return status == 401 ? "The server refused the token (HTTP 401)." : "Server error \(status): \(message)"
            case let .rejected(message): return "The server refused the request: \(message)"
            }
        }
        return error.localizedDescription
    }

}

private extension String {
    var nonEmptyLabel: String? { isEmpty ? nil : self }
}
