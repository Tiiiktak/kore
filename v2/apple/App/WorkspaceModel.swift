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

@MainActor
final class WorkspaceModel: ObservableObject {
    @Published var address = ""
    @Published var token = ""
    @Published var host: KoreHost?
    @Published var blocks: [KoreBlock] = []
    @Published var tree: KoreLayoutTree?
    @Published var selectedSession: String?
    @Published var selectedBlock: String?
    @Published var error: String?
    @Published var busy = false
    @Published var connected = false
    @Published var localZoom = false
    @Published private(set) var terminalState: KoreTerminalStreamController.State = .idle
    @Published private(set) var terminalLayoutTree: KoreLayoutTree?
    @Published private(set) var terminalPanes: [String: KoreTerminalPaneState] = [:]
    @Published private(set) var terminalRTTms: Int?
    @Published private(set) var terminalShouldRetry = false
    @Published private(set) var serverZoomedBlock: String?
    #if os(iOS)
    /// Session summaries from `GET /api/v2/sessions` (`session.list`) when supported by the daemon.
    @Published private(set) var sessionSummaries: [KoreSessionSummary] = []
    #endif
    @Published private(set) var undoCloseEntries: [KoreUndoCloseEntry] = []
    @Published var pendingPrompt: KoreUIPrompt?
    /// A paste waiting for the person's go-ahead ("Paste Unsafe Text?").
    @Published var unsafePaste: KoreUnsafePaste?
    @Published private(set) var lastOpenURL: URL?
    @Published private(set) var terminalNotifications: [KoreTerminalNotification] = []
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
    private static var autoConnectUsed = false
    /// Last size each pane's view reported, kept for blocks that are not
    /// tracked yet; pruned to the blocks that exist.
    private var terminalSizes: [String: (cols: Int, rows: Int)] = [:]
    #if os(iOS)
    /// Active visible pane views currently claiming PTY size reporting for each block,
    /// so releasing a hidden pane in one iPad scene never drops another visible scene's size.
    private var visibleSizeReporters: [String: Set<UUID>] = [:]
    #endif
    private var terminalObservers: [AnyCancellable] = []
    private var generation = 0

    var sessions: [String] { Array(Set(blocks.map(\.sessionID))).sorted() }
    var sessionBlocks: [KoreBlock] { blocks.filter { $0.sessionID == selectedSession } }
    func block(_ id: String) -> KoreBlock? { blocks.first { $0.id == id } }

    /// The live terminal layout is authoritative once the WebSocket has
    /// delivered a tree for the current connection. REST remains the initial
    /// fallback while the terminal stream is connecting.
    var effectiveLayoutTree: KoreLayoutTree? {
        terminalLayoutTree ?? tree
    }

    /// Today's v2.0 data as a v2.1 session view: the host's one layout
    /// tree is one window with one tiled layer; blocks the tree doesn't
    /// place are detached. Views draw through this until the v2.1 daemon
    /// sends `session.view` itself.
    var objectModel: KoreAdaptedObjectModel? {
        guard let host else { return nil }
        var adapted = KoreObjectModelAdapter.adapt(blocks: blocks, tree: effectiveLayoutTree, host: host)
        // A zoom from the REST reply or the stream may be newer than the tree.
        if let zoomed = effectiveZoomedBlock, !adapted.view.windows.isEmpty,
           adapted.view.windows[0].layers.contains(where: { $0.layout?.contains(zoomed) == true }) {
            adapted.view.windows[0].tiledZoomedBlockID = zoomed
            adapted.view.windows[0].zoomedBlockID = zoomed
        }
        return adapted
    }

    var effectiveZoomedBlock: String? {
        terminalLayoutTree?.zoomedBlock ?? serverZoomedBlock ?? tree?.zoomedBlock
    }

    func connect() async {
        guard !busy else { return }
        guard let url = URL(string: address.trimmingCharacters(in: .whitespacesAndNewlines)),
              let endpoint = try? KoreEndpoint(baseURL: url, token: token) else {
            error = "请输入有效的 HTTP 或 HTTPS 地址。"; return
        }
        generation += 1
        resources = nil; host = nil; blocks = []; tree = nil
        selectedSession = nil; selectedBlock = nil; connected = false; localZoom = false
        #if os(iOS)
        sessionSummaries = []
        #endif
        let current = generation
        // Never send the token to a server reached via an HTTP redirect.
        let config = URLSessionConfiguration.ephemeral
        let session = URLSession(configuration: config, delegate: RedirectGuard(), delegateQueue: nil)
        let client = KoreResources(http: KoreHTTPClient(endpoint: endpoint, session: session))
        busy = true; error = nil
        do {
            async let newHost = client.host()
            async let newBlocks = client.blocks()
            async let newTree = client.layoutTree()
            let result = try await (newHost, newBlocks, newTree)
            guard generation == current else { return }
            host = result.0; blocks = result.1; tree = result.2
            resources = client; connected = true
            serverZoomedBlock = result.2.zoomedBlock
            reconcileSelection(synchronizeStream: false)
            startTerminalStream(endpoint: endpoint)
            await refreshUndoClose()
            #if os(iOS)
            await refreshSessionSummaries()
            #endif
        } catch {
            guard generation == current else { return }
            self.error = Self.message(error)
        }
        if generation == current { busy = false }
    }

    /// Connects at launch when the `KoreAutoConnectURL` default is set, e.g.
    /// `-KoreAutoConnectURL http://127.0.0.1:18298 -KoreAutoConnectTokenFile
    /// /path/to/token`. The token is read from the file named by
    /// `KoreAutoConnectTokenFile` so it never appears in arguments or
    /// defaults; it is kept only for this run, like a typed token.
    /// Connects at launch, for development and end-to-end checks:
    /// `-KoreAutoConnectURL http://127.0.0.1:18298 -KoreAutoConnectTokenFile
    /// /path/to/token`. See `KoreAutoConnect` for what is accepted. Runs at
    /// most once per process and never after a manual disconnect.
    func autoConnectFromLaunchArguments(_ arguments: [String] = ProcessInfo.processInfo.arguments) async {
        guard !Self.autoConnectUsed, !connected, !busy,
              let request = KoreAutoConnect.parse(arguments: arguments) else { return }
        Self.autoConnectUsed = true
        do {
            let token = try await KoreAutoConnect.readToken(at: request.tokenFile)
            address = request.url.absoluteString
            self.token = token
            await connect()
        } catch {
            self.error = "自动连接失败：\(error.localizedDescription)"
        }
    }

    func refresh() async {
        guard let resources, !busy else { return }
        let current = generation
        busy = true; error = nil
        do {
            async let newHost = resources.host()
            async let newBlocks = resources.blocks()
            async let newTree = resources.layoutTree()
            let result = try await (newHost, newBlocks, newTree)
            guard generation == current else { return }
            host = result.0; blocks = result.1; tree = result.2
            serverZoomedBlock = result.2.zoomedBlock
            reconcileSelection(synchronizeStream: false)
            synchronizeTerminalStream()
            await refreshUndoClose()
            #if os(iOS)
            await refreshSessionSummaries()
            #endif
        } catch {
            guard generation == current else { return }
            self.error = Self.message(error)
        }
        if generation == current { busy = false }
    }

    func split(block id: String, direction: String) async {
        guard let resources, !busy else { return }
        let current = generation
        busy = true; error = nil
        do {
            let result = try await resources.split(KoreSplitRequest(dir: direction, blockID: id))
            guard current == generation else { return }
            tree = result.tree
            if let created = result.createdBlock { blocks.removeAll { $0.id == created.id }; blocks.append(created); selectedSession = created.sessionID; selectedBlock = created.id }
            busy = false
            synchronizeTerminalStream()
            await refresh()
            // The daemon may have moved focus as part of the split; mirror it
            // over the terminal stream when the socket is already open.
            if let created = result.createdBlock {
                terminalStream?.select(block: created.id)
            }
        } catch {
            guard current == generation else { return }
            self.error = Self.message(error); busy = false
        }
    }

    func disconnect() {
        generation += 1; resources = nil; host = nil; blocks = []; tree = nil
        terminalStream?.stop()
        terminalStream = nil
        terminalLayoutTree = nil
        terminalObservers.removeAll()
        terminalState = .idle
        terminalLayoutTree = nil
        terminalPanes = [:]
        terminalSizes = [:]
        #if os(iOS)
        visibleSizeReporters = [:]
        #endif
        terminalRTTms = nil
        terminalShouldRetry = false
        serverZoomedBlock = nil
        undoCloseEntries = []
        #if os(iOS)
        sessionSummaries = []
        #endif
        pendingPrompt = nil
        lastOpenURL = nil
        terminalNotifications = []
        selectedSession = nil; selectedBlock = nil; connected = false; busy = false
        token = ""; error = nil; localZoom = false
        Self.autoConnectUsed = true
    }
    func select(session: String) {
        selectedSession = session; selectedBlock = sessionBlocks.first?.id; localZoom = false
        synchronizeTerminalStream()
    }
    func select(block: String) {
        guard selectedBlock != block else { return }
        selectedBlock = block
        synchronizeTerminalStream()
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

    func zoom(block id: String?) async {
        guard let resources else { return }
        do {
            let result = try await resources.zoom(blockID: id)
            serverZoomedBlock = result.zoomedBlock
            if result.tree.revision >= (terminalLayoutTree?.revision ?? 0) {
                // The stream will normally deliver the same tree; keeping the
                // REST result as a fallback avoids a one-frame flicker.
                terminalLayoutTree = result.tree
            }
        } catch {
            self.error = Self.message(error)
        }
    }

    /// Moves the divider of split `id` to `ratio` (the share of its first
    /// child). The v2.0 daemon resizes "the nearest ancestor split of a
    /// block in a direction", so this picks a block whose nearest split in
    /// that direction is this one. Returns false when no block qualifies
    /// (both children are splits in the same direction).
    @discardableResult
    func resizeSplit(id: String, ratio: Double) async -> Bool {
        guard let resources, let root = effectiveLayoutTree?.root,
              let (direction, anchor) = Self.resizeAnchor(in: root, splitID: id) else { return false }
        do {
            let tree = try await resources.resizeLayout(blockID: anchor, dir: direction, ratio: ratio)
            if tree.revision >= (terminalLayoutTree?.revision ?? 0) { terminalLayoutTree = tree }
            return true
        } catch {
            self.error = Self.message(error)
            return false
        }
    }

    /// The direction of split `splitID` and a block it is the nearest
    /// split of in that direction.
    static func resizeAnchor(in node: KoreLayoutNode, splitID: String) -> (String, String)? {
        func anchor(_ node: KoreLayoutNode, _ direction: String) -> String? {
            switch node {
            case .leaf(let id): return id
            case let .split(_, d, _, a, b): return d == direction ? nil : (anchor(a, direction) ?? anchor(b, direction))
            case .unknown: return nil
            }
        }
        switch node {
        case let .split(id, direction, _, a, b):
            if id == splitID { return (anchor(a, direction) ?? anchor(b, direction)).map { (direction, $0) } }
            return resizeAnchor(in: a, splitID: splitID) ?? resizeAnchor(in: b, splitID: splitID)
        default:
            return nil
        }
    }

    /// Starts a new shell. The v2.0 daemon has one layout per host, so
    /// this is how New Tab and New Session behave until v2.1 windows land.
    /// v2.0 has one window per session, so each pane is a tab row in the
    /// sidebar, in layout order.
    func tabs(in session: String) -> [String] {
        let ids = blocks.filter { $0.sessionID == session }.map(\.id)
        guard let root = effectiveLayoutTree?.root else { return ids }
        let ordered = Self.leaves(of: root).filter(ids.contains)
        return ordered + ids.filter { !ordered.contains($0) }
    }

    /// Every tab in sidebar order, for `client.tab.next` and `.goto`.
    var tabOrder: [String] { sessions.flatMap(tabs(in:)) }

    /// `pane.move`: puts the block on the `direction` side of `target`.
    func moveBlock(_ id: String, beside target: String, direction: String) async {
        guard let resources else { return }
        do {
            let tree = try await resources.moveBlock(blockID: id, targetBlockID: target, dir: direction)
            if tree.revision >= (terminalLayoutTree?.revision ?? 0) { terminalLayoutTree = tree }
            await refresh()
        } catch {
            self.error = Self.message(error)
        }
    }

    func createBlock(cwd: String? = nil) async {
        guard let resources else { return }
        do {
            let block = try await resources.createBlock(KoreCreateBlock(cwd: cwd))
            blocks.removeAll { $0.id == block.id }
            blocks.append(block)
            selectedSession = block.sessionID
            selectedBlock = block.id
            synchronizeTerminalStream()
            await refresh()
        } catch {
            self.error = Self.message(error)
        }
    }

    func closeBlock(_ id: String) async {
        guard let resources else { return }
        do {
            _ = try await resources.undoClose(action: "close", name: id, undoableForSecs: 60)
            await refresh()
        } catch {
            self.error = Self.message(error)
        }
    }

    func restoreUndoClose(_ entry: KoreUndoCloseEntry) async {
        guard let resources else { return }
        do {
            let result = try await resources.undoClose(action: "restore", undoID: entry.undoID)
            if let block = result.block ?? result.session {
                if !blocks.contains(where: { $0.id == block.id }) { blocks.append(block) }
                selectedSession = block.sessionID
                selectedBlock = block.id
            }
            await refresh()
        } catch {
            self.error = Self.message(error)
        }
    }

    func refreshUndoClose() async {
        guard let resources else { return }
        do {
            let data = try await resources.http.send(path: "/api/v2/undo-close")
            undoCloseEntries = try JSONDecoder().decode(UndoCloseListResponse.self, from: data).entries
        } catch {
            // Undo-close is an enhancement; a failure must not poison the main
            // workspace error banner.
        }
    }

    #if os(iOS)
    func refreshSessionSummaries() async {
        guard let resources else { return }
        let current = generation
        do {
            let data = try await resources.http.send(path: "/api/v2/sessions")
            guard generation == current else { return }
            sessionSummaries = try JSONDecoder().decode(KoreSessionListResponse.self, from: data).sessions
        } catch {
            // `/api/v2/sessions` is a v2.1 read-only alias (`session.list`);
            // v2.0 daemons do not expose it, so failures must not poison `error`.
        }
    }
    #endif

    func sendText(to blockID: String, text: String) async {
        guard let resources else { return }
        do {
            try await resources.sendInput(name: blockID, text: text)
        } catch {
            self.error = Self.message(error)
        }
    }

    func capture(blockID: String, lines: Int = 200) async -> KoreBlockCapture? {
        guard let resources else { return nil }
        do {
            return try await resources.captureBlock(name: blockID, lines: lines)
        } catch {
            self.error = Self.message(error)
            return nil
        }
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
        let session = URLSession(configuration: config, delegate: RedirectGuard(), delegateQueue: nil)
        let stream = KoreTerminalStreamController(endpoint: endpoint,
                                                  identity: KoreClientIdentity.generate(kind: Self.clientKind),
                                                  clientKind: Self.clientKind, session: session,
                                                  frameScheduler: KoreDisplayFrameClock())
        terminalStream = stream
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
            stream.$layoutTree.sink { [weak self, weak stream] tree in
                guard self?.terminalStream === stream else { return }
                self?.terminalLayoutTree = tree
                if let zoomed = tree?.zoomedBlock, !zoomed.isEmpty {
                    self?.serverZoomedBlock = zoomed
                }
                self?.synchronizeTerminalStream()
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

    /// Tracks every pane the current view shows, so split panes stay live
    /// and keep their engines while focus moves between them; panes of
    /// closed blocks or other sessions are dropped. The selected pane gets
    /// the daemon's priority tier.
    private func synchronizeTerminalStream() {
        guard connected, let terminalStream else { return }
        let known = Set(blocks.map(\.id))
        terminalSizes = terminalSizes.filter { known.contains($0.key) }
        #if os(iOS)
        visibleSizeReporters = visibleSizeReporters.filter { known.contains($0.key) }
        #endif
        let tracked = visibleTerminalBlocks()
        terminalStream.setTrackedBlocks(tracked)
        for id in tracked {
            if let size = terminalSizes[id] { terminalStream.reportViewportSize(blockID: id, cols: size.cols, rows: size.rows) }
        }
        terminalStream.select(block: selectedBlock)
    }

    /// Blocks drawn by `WorkspaceContent` for the current state, in layout order.
    private func visibleTerminalBlocks() -> [String] {
        // Zooming (server or local) only hides the other panes; they stay
        // tracked so unzooming shows them without a fresh snapshot.
        let sessionIDs = Set(sessionBlocks.map(\.id))
        var blocks: [String] = []
        if let root = effectiveLayoutTree?.root {
            let leaves = Self.leaves(of: root)
            if let selected = selectedBlock, leaves.contains(selected) {
                // The v2.0 tree is one per host and holds blocks of many
                // sessions; the shell draws it whole, and every visible
                // pane streams (Rex: all visible panes are live).
                let known = Set(self.blocks.map(\.id))
                blocks = leaves.filter { known.contains($0) }
            } else {
                blocks = leaves.filter { sessionIDs.contains($0) }
            }
        }
        if blocks.isEmpty { blocks = sessionBlocks.map(\.id) }
        if let zoomed = effectiveZoomedBlock, sessionIDs.contains(zoomed), !blocks.contains(zoomed) { blocks.append(zoomed) }
        return blocks
    }

    private static func leaves(of node: KoreLayoutNode) -> [String] {
        switch node {
        case let .leaf(id): return [id]
        case let .split(_, _, _, a, b): return leaves(of: a) + leaves(of: b)
        case .unknown: return []
        }
    }

    private func reconcileSelection(synchronizeStream: Bool = true) {
        if !sessions.contains(selectedSession ?? "") { selectedSession = sessions.first }
        if !sessionBlocks.contains(where: { $0.id == selectedBlock }) { selectedBlock = sessionBlocks.first?.id }
        if synchronizeStream {
            synchronizeTerminalStream()
        }
    }
    private static func message(_ error: Error) -> String {
        if let api = error as? KoreAPIError {
            switch api {
            case .invalidResponse: return "服务器响应无效。"
            case let .server(status, message): return "服务器错误 \(status)  \(message)"
            case let .rejected(message): return "服务器拒绝请求  \(message)"
            }
        }
        return error.localizedDescription
    }

    private struct UndoCloseListResponse: Decodable {
        let entries: [KoreUndoCloseEntry]
        enum CodingKeys: String, CodingKey { case entries, items }
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            entries = try c.decodeIfPresent([KoreUndoCloseEntry].self, forKey: .entries)
                ?? c.decode([KoreUndoCloseEntry].self, forKey: .items)
        }
    }
}

final class RedirectGuard: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}
