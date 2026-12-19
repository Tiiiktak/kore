import Foundation
import Combine
import KoreProtocol
import KoreTerminalCore

struct KoreTerminalViewport: Equatable {
    var cols: Int = 0
    var rows: Int = 0
    var cursorX: Int = 0
    var cursorY: Int = 0
    var cursorVisible: Bool = true
    var cursorStyle: UInt8 = 0
    var modeBits: UInt32 = 0
    var title: String = ""
    var cwd: String = ""
    /// Snapshot plus appended output as one ANSI string. Only filled when
    /// the VT engine is unavailable (see `TerminalStreamModel.usesEngine`).
    var ansi: String = ""
}

struct KoreTerminalPaneState: Equatable {
    var blockID: String
    var subID: UInt16
    var viewport = KoreTerminalViewport()
    var scrollback = KoreScrollbackState()
    /// The screen to draw, from the pane's VT engine; nil until the first
    /// snapshot. Published at most once per display frame.
    var grid: KoreTerminalGrid?
    /// Selection in `grid` coordinates.
    var selection: KoreGridSelection?
    /// Rows scrolled back into history; 0 follows output.
    var scrollOffset = 0
    var input = KoreInputTrackingState()
    var programStatus = KoreProgramStatusState()
    var progress = KoreTerminalProgressState()
    var lastSemanticPrompt: KoreSemanticPromptEvent?
    var notifications: [KoreTerminalNotification] = []
    var started = false
    var paused = false
    var lastError: String?
}

/// Owns the real v2 WebSocket lifecycle for one workspace connection.
///
/// This is intentionally separate from the REST `WorkspaceModel`. The stream
/// model binds a stable identity, keeps the server's authoritative layout tree
/// live, restores terminal output by `since_seq`, and exposes a per-block input
/// API with a retry queue keyed by `client_seq`.
///
/// Each tracked pane gets a `KoreTerminalPaneRenderState` (a libghostty-vt
/// engine) that replays the stream; its grid is published into
/// `panes[id].grid` at most once per display frame. Builds without the
/// engine (x86_64 iOS simulator) keep the snapshot ANSI string instead.
@MainActor
final class TerminalStreamModel: ObservableObject {
    enum State: Equatable {
        case idle
        case connecting
        case open
        case reconnecting
        case failed(String)
    }

    @Published private(set) var state: State = .idle
    @Published private(set) var layoutTree: KoreLayoutTree?
    @Published private(set) var panes: [String: KoreTerminalPaneState] = [:]
    @Published private(set) var lastBootID: String?
    @Published private(set) var lastRTTms: Int?
    @Published var selectedBlock: String?

    /// Whether panes are rendered from the VT engine's grid.
    static let usesEngine = KoreVTEngine.isSupported

    private let endpoint: KoreEndpoint
    private let session: URLSession
    private let identity: KoreClientIdentity
    private let socketLifecycle = KoreWebSocketLifecycle()
    private var socket: KoreWebSocket?
    private var events: AsyncThrowingStream<KoreWebSocketEvent, Error>?
    private var readerTask: Task<Void, Never>?
    private var reconnectTask: Task<Void, Never>?
    private var pingTask: Task<Void, Never>?
    private var layoutRefreshTask: Task<Void, Never>?
    private var lastPingSentAt: Date?
    private var hasOpened = false
    private var intentionalClose = false
    private var attempt = 0
    private var nextSubID: UInt16 = 1
    private var desiredBlocks: [String: UInt16] = [:]
    private var desiredOrder: [String] = []
    private var pendingLayoutSubID: UInt16 = 0
    private var lastLayoutRevision: UInt64 = 0
    private var lastKnownIdentity: String?
    private var isSocketOpen = false
    private var connectionGeneration: UInt64 = 0
    /// Stream positions per block. Kept out of `panes` so that `TERM_DATA`
    /// does not republish the panes on every frame.
    private var syncStates: [String: KoreTerminalSyncState] = [:]
    private var renderStates: [String: KoreTerminalPaneRenderState] = [:]
    /// Last size each pane's view asked for, re-sent when the block is
    /// (re)subscribed so a size reported before the socket opened is kept.
    private var desiredSizes: [String: (cols: Int, rows: Int)] = [:]
    private let frameClock = DisplayFrameClock()
    private lazy var frames = KoreFrameCoalescer<String> { [weak self] in self?.frameClock.requestFrame() }

    init(endpoint: KoreEndpoint, identity: KoreClientIdentity, session: URLSession? = nil) {
        self.endpoint = endpoint
        self.identity = identity
        if let session {
            self.session = session
        } else {
            let config = URLSessionConfiguration.ephemeral
            config.waitsForConnectivity = false
            self.session = URLSession(configuration: config, delegate: StreamRedirectGuard(), delegateQueue: nil)
        }
        frameClock.onFrame = { [weak self] in
            MainActor.assumeIsolated { self?.publishFrame() }
        }
    }

    deinit {
        readerTask?.cancel()
        reconnectTask?.cancel()
        pingTask?.cancel()
        layoutRefreshTask?.cancel()
        socketLifecycle.cancel()
    }

    func start() {
        guard case .idle = state else { return }
        intentionalClose = false
        Task { await openSocket() }
    }

    func stop() {
        intentionalClose = true
        reconnectTask?.cancel()
        pingTask?.cancel()
        readerTask?.cancel()
        socketLifecycle.cancel()
        socket = nil
        events = nil
        readerTask = nil
        pingTask = nil
        reconnectTask = nil
        layoutRefreshTask?.cancel()
        layoutRefreshTask = nil
        isSocketOpen = false
        hasOpened = false
        state = .idle
    }

    func restart() {
        stop()
        intentionalClose = false
        hasOpened = false
        lastBootID = nil
        lastKnownIdentity = nil
        attempt = 0
        panes.removeAll()
        syncStates.removeAll()
        renderStates.removeAll()
        frames.removeAll()
        layoutTree = nil
        lastLayoutRevision = 0
        pendingLayoutSubID = 0
        selectedBlock = nil
        lastBootID = nil
        lastKnownIdentity = nil
        lastRTTms = nil
        Task { await openSocket() }
    }

    /// Replace the terminal blocks whose output should be mirrored on this
    /// connection. Calling this with the same set is idempotent. Layout-only
    /// panes remain subscribed to `layout_tree` updates.
    func setTrackedBlocks(_ blockIDs: [String]) {
        var seen = Set<String>()
        let nextOrder = blockIDs.filter { seen.insert($0).inserted }
        let nextSet = Set(nextOrder)
        let previousSet = Set(desiredOrder)

        for id in desiredOrder where !nextSet.contains(id) {
            if let old = panes[id] {
                if old.subID != 0, let socket {
                    Task { try? await socket.unsubscribe(id: id) }
                }
                panes[id]?.subID = 0
                panes[id]?.started = false
            }
            desiredBlocks.removeValue(forKey: id)
            renderStates.removeValue(forKey: id)
            syncStates.removeValue(forKey: id)
            frames.remove(id)
        }
        desiredOrder = nextOrder
        for id in nextOrder where desiredBlocks[id] == nil {
            let subID = allocateSubID()
            desiredBlocks[id] = subID
            panes[id] = KoreTerminalPaneState(blockID: id, subID: subID)
            syncStates[id] = KoreTerminalSyncState()
            if Self.usesEngine {
                renderStates[id] = KoreTerminalPaneRenderState()
            }
        }
        if previousSet != nextSet {
            lastLayoutRevision = 0
        }
        if let socket, case .open = state {
            Task { [weak self] in
                guard let self else { return }
                await self.subscribeAll(on: socket)
            }
        }
    }

    func select(block id: String?) {
        selectedBlock = id
        guard let id, let pane = panes[id], pane.subID != 0, let socket else { return }
        Task { try? await socket.focus(id: id) }
    }

    /// Send terminal input. `sequenced: true` participates in the at-most-once
    /// retry queue; `false` is for fire-and-forget control bytes (for example a
    /// user pressing Ctrl-C while the connection is already degraded).
    @discardableResult
    func sendInput(blockID: String, bytes: Data, sequenced: Bool = true) -> Bool {
        guard let pane = panes[blockID], pane.subID != 0, isSocketOpen, let socket else { return false }
        let subID = pane.subID
        // Typing returns a scrolled-back view to the live screen.
        if let state = renderStates[blockID], state.scrollToBottom() {
            frames.markDirty(blockID)
        }
        let item = panes[blockID]!.input.enqueue(bytes, sequenced: sequenced)
        let seq = item?.clientSeq ?? 0
        let payload = item?.bytes ?? bytes
        Task { [weak self] in
            do {
                try await socket.sendInput(subID: subID, clientSeq: seq, bytes: payload)
            } catch {
                await self?.handleDisconnect(message: error.localizedDescription)
            }
        }
        return true
    }

    func sendText(_ text: String, blockID: String) {
        guard let data = text.data(using: .utf8) else { return }
        sendInput(blockID: blockID, bytes: data)
    }

    func reportViewportSize(blockID: String, cols: Int, rows: Int) {
        guard cols > 0, rows > 0 else { return }
        desiredSizes[blockID] = (cols, rows)
        guard let pane = panes[blockID], pane.subID != 0, isSocketOpen, let socket else { return }
        Task {
            do {
                try await socket.ownBlock(name: blockID, action: "take", cols: UInt16(cols), rows: UInt16(rows))
            } catch {
                await self.handleDisconnect(message: error.localizedDescription)
            }
        }
    }

    /// Request the next older page of scrollback history for a pane.
    ///
    /// The request is deduplicated while a page is in flight. `count` is
    /// clamped by the protocol layer to the daemon's 1...2000 range.
    func loadScrollback(blockID: String, count: Int = 200) {
        guard let pane = panes[blockID], pane.subID != 0 else { return }
        // With the engine, history the engine already holds is not fetched:
        // pages end where the engine's own scrollback begins.
        let engineLine = renderStates[blockID].map { $0.nextHistoryRequestLine }
        if case .some(.none) = engineLine { return }
        guard let pageLine = panes[blockID]?.scrollback.beginLoadPage(count: count) else { return }
        let beforeLine = engineLine.flatMap { $0 } ?? pageLine
        let subID = pane.subID
        guard let socket else {
            panes[blockID]?.scrollback.cancelLoadPage()
            return
        }
        Task { [weak self] in
            do {
                try await socket.requestScrollback(subID: subID, beforeLine: beforeLine, count: count)
            } catch {
                await self?.failScrollbackLoad(blockID: blockID, error: error)
            }
        }
    }

    private func failScrollbackLoad(blockID: String, error: Error) {
        panes[blockID]?.scrollback.cancelLoadPage()
        handleDisconnect(message: error.localizedDescription)
    }

    func pause(blockID: String) {
        guard let pane = panes[blockID], let socket else { return }
        panes[blockID]?.paused = true
        if pane.started {
            Task { try? await socket.pause(id: pane.blockID) }
        }
    }

    func resume(blockID: String) {
        guard let pane = panes[blockID], pane.subID != 0, let socket else { return }
        panes[blockID]?.paused = false
        guard pane.started == false else {
            // pause suppresses output without tearing down the subscription;
            // ask the server for a catch-up viewport from our current watermark.
            resumeSubscription(blockID: blockID, socket: socket)
            return
        }
        let since = syncStates[blockID]?.resumeSinceSeq ?? 0
        Task { try? await socket.resume(id: pane.blockID, sinceSeq: since) }
    }

    private func resumeSubscription(blockID: String, socket: KoreWebSocket) {
        guard let pane = panes[blockID], pane.subID != 0 else { return }
        let since = syncStates[blockID]?.resumeSinceSeq ?? 0
        Task { [weak self] in
            try? await socket.subscribe(
                id: blockID,
                subID: pane.subID,
                name: blockID,
                sinceSeq: since,
                wantScrollback: false
            )
            await self?.setPaused(false, blockID: blockID)
        }
    }

    private func setPaused(_ paused: Bool, blockID: String) {
        panes[blockID]?.paused = paused
    }

    // MARK: - Scrolling and selection (engine panes)

    /// Scrolls a pane `lines` rows toward older output (negative: newer),
    /// fetching older daemon history when the top is reached.
    func scroll(blockID: String, lines: Int) {
        guard let state = renderStates[blockID] else { return }
        if state.scroll(by: lines) {
            frames.markDirty(blockID)
        }
        if lines > 0, state.needsOlderHistory {
            loadScrollback(blockID: blockID)
        }
    }

    func scrollToBottom(blockID: String) {
        guard let state = renderStates[blockID], state.scrollToBottom() else { return }
        frames.markDirty(blockID)
    }

    func beginSelection(blockID: String, at point: KoreGridPoint, rectangular: Bool) {
        guard let state = renderStates[blockID] else { return }
        state.beginSelection(at: point, rectangular: rectangular)
        panes[blockID]?.selection = state.selection
    }

    func extendSelection(blockID: String, to point: KoreGridPoint) {
        guard let state = renderStates[blockID] else { return }
        state.extendSelection(to: point)
        if panes[blockID]?.selection != state.selection {
            panes[blockID]?.selection = state.selection
        }
    }

    func clearSelection(blockID: String) {
        guard let state = renderStates[blockID] else { return }
        state.clearSelection()
        if panes[blockID]?.selection != nil {
            panes[blockID]?.selection = nil
        }
    }

    func selectedText(blockID: String) -> String? {
        renderStates[blockID]?.selectedText()
    }

    /// Display-frame callback: publishes the grids of panes that changed.
    private func publishFrame() {
        let ids = frames.takeFrame()
        guard !ids.isEmpty else { return }
        var updated = panes
        var changed = false
        for id in ids {
            guard let state = renderStates[id], updated[id] != nil else { continue }
            if let grid = state.publish() {
                updated[id]?.grid = grid
                updated[id]?.viewport.title = grid.title
                updated[id]?.viewport.cwd = grid.cwd
                // The engine's modes drive input encoding (cursor keys,
                // bracketed paste, mouse reporting).
                updated[id]?.viewport.modeBits = grid.modeBits
                updated[id]?.viewport.cursorX = grid.cursor.col
                updated[id]?.viewport.cursorY = grid.cursor.row
                updated[id]?.viewport.cursorVisible = grid.cursor.visible
                changed = true
            }
            if updated[id]?.selection != state.selection || updated[id]?.scrollOffset != state.scrollOffset {
                updated[id]?.selection = state.selection
                updated[id]?.scrollOffset = state.scrollOffset
                changed = true
            }
        }
        if changed { panes = updated }
    }

    // MARK: - Connection lifecycle

    private func openSocket() async {
        connectionGeneration &+= 1
        let generation = connectionGeneration
        reconnectTask?.cancel()
        pingTask?.cancel()
        readerTask?.cancel()
        socketLifecycle.cancel()
        isSocketOpen = false

        state = hasOpened ? .reconnecting : .connecting
        do {
            let socket = try KoreWebSocket(endpoint: endpoint, session: session, lifecycle: socketLifecycle)
            self.socket = socket
            let stream = try await socket.start()
            events = stream
            readerTask = Task { [weak self] in
                await self?.consume(stream: stream, socket: socket, generation: generation)
            }
            try await socket.bindIdentity(identity.clientID, kind: "macos")
        } catch {
            guard generation == connectionGeneration else { return }
            state = .failed(error.localizedDescription)
            scheduleReconnect()
        }
    }

    private func consume(
        stream: AsyncThrowingStream<KoreWebSocketEvent, Error>,
        socket: KoreWebSocket,
        generation: UInt64
    ) async {
        do {
            for try await event in stream {
                let action: @MainActor () async -> Void = { [weak self] in
                    guard let self, self.connectionGeneration == generation else { return }
                    switch event {
                    case .hello(let hello):
                        self.handleHello(hello, socket: socket)
                    case .text(let text):
                        self.handleText(text)
                    case .binary(let data):
                        self.handleBinary(data)
                    }
                }
                await action()
            }
            guard !intentionalClose, !Task.isCancelled, connectionGeneration == generation else { return }
            handleDisconnect(message: "connection closed")
        } catch {
            guard !intentionalClose, !Task.isCancelled, connectionGeneration == generation else { return }
            handleDisconnect(message: error.localizedDescription)
        }
    }

    private func handleHello(_ hello: KoreWebSocketHello, socket: KoreWebSocket) {
        let isReconnect = hasOpened
        let restarted = isReconnect && hello.bootID != nil && hello.bootID != lastBootID
        let boundID = hello.dedupClientID ?? hello.clientID
        let identityChanged = lastKnownIdentity.map { $0 != boundID } ?? false
        hasOpened = true
        attempt = 0
        lastBootID = hello.bootID
        lastKnownIdentity = boundID
        state = .open
        isSocketOpen = true

        if restarted || identityChanged {
            for id in desiredOrder {
                syncStates[id] = KoreTerminalSyncState()
                panes[id]?.input.discardPending(reason: "daemon_or_identity_changed")
                if let state = renderStates[id] {
                    state.resetForGap()
                    state.updateServerHistory([:])
                    frames.markDirty(id)
                }
                panes[id]?.selection = nil
                panes[id]?.viewport = KoreTerminalViewport()
                panes[id]?.scrollback.reset()
                panes[id]?.programStatus.clear()
                panes[id]?.progress.clear()
                panes[id]?.lastSemanticPrompt = nil
                panes[id]?.notifications.removeAll()
            }
        }

        startHeartbeat()
        Task { [weak self] in
            guard let self else { return }
            await self.subscribeAll(on: socket)
            if let selectedBlock = self.selectedBlock {
                try? await socket.focus(id: selectedBlock)
            }
        }
    }

    private func subscribeAll(on socket: KoreWebSocket) async {
        // One layout subscription carries the authoritative tree and refreshes
        // itself on every server layout mutation broadcast.
        if pendingLayoutSubID == 0 {
            pendingLayoutSubID = allocateSubID()
        }
        let layoutSubID = pendingLayoutSubID
        try? await socket.subscribeLayout(id: "__layout__", subID: layoutSubID)
        scheduleLayoutRefresh(subID: layoutSubID)
        for blockID in desiredOrder {
            guard let pane = panes[blockID], pane.subID != 0 else { continue }
            let since = syncStates[blockID]?.resumeSinceSeq ?? 0
            try? await socket.subscribe(
                id: blockID,
                subID: pane.subID,
                name: blockID,
                sinceSeq: since,
                wantScrollback: false
            )
            panes[blockID]?.started = true
            panes[blockID]?.paused = false
            let size = desiredSizes[blockID]
            try? await socket.ownBlock(name: blockID, action: "take",
                                       cols: size.map { UInt16(clamping: $0.cols) },
                                       rows: size.map { UInt16(clamping: $0.rows) })
            replayPendingInput(blockID: blockID, on: socket)
        }
    }

    /// Layout mutations are broadcast on the daemon event bus. This low-rate
    /// control refresh is a recovery path for a layout broadcast missed while
    /// the socket was suspended; it does not create terminal subscriptions.
    private func scheduleLayoutRefresh(subID: UInt16) {
        layoutRefreshTask?.cancel()
        layoutRefreshTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 15_000_000_000)
                guard !Task.isCancelled, let self, self.isSocketOpen, let socket = self.socket else { return }
                try? await socket.subscribeLayout(id: "__layout__", subID: subID)
            }
        }
    }

    private func handleText(_ text: String) {
        guard let data = text.data(using: .utf8),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let type = object["t"] as? String else { return }
        switch type {
        case "layout_tree":
            guard let treeData = try? JSONSerialization.data(withJSONObject: object["tree"] ?? [:]),
                  let tree = try? JSONDecoder().decode(KoreLayoutTree.self, from: treeData) else { return }
            if tree.revision >= lastLayoutRevision {
                lastLayoutRevision = tree.revision
                layoutTree = tree
            }
        case "term_input_ack":
            guard let id = object["id"] as? String,
                  var pane = panes[id],
                  let seqNumber = object["client_seq"] as? NSNumber else { return }
            let seq = seqNumber.uint64Value
            let ok = object["ok"] as? Bool ?? true
            if ok {
                _ = pane.input.acknowledge(seq)
            } else {
                _ = pane.input.reject(seq, error: object["error"] as? String ?? "input rejected")
                panes[id]?.lastError = object["error"] as? String
            }
            panes[id] = pane
        case "geom":
            guard let id = object["id"] as? String,
                  let cols = object["cols"] as? NSNumber,
                  let rows = object["rows"] as? NSNumber else { return }
            panes[id]?.viewport.cols = cols.intValue
            panes[id]?.viewport.rows = rows.intValue
            resizeEngine(blockID: id, cols: cols.intValue, rows: rows.intValue)
        case "err":
            let message = object["error"] as? String ?? "server error"
            if let id = object["id"] as? String, panes[id] != nil {
                panes[id]?.lastError = message
            } else {
                state = .failed(message)
            }
        case "pong":
            if let sent = lastPingSentAt {
                lastRTTms = Int(Date().timeIntervalSince(sent) * 1000)
                lastPingSentAt = nil
            }
        default:
            break
        }
    }

    private func handleBinary(_ raw: Data) {
        guard let frame = try? BinaryFrame.decode(raw) else { return }
        switch frame.type {
        case .termViewport:
            guard let snapshot = try? ViewportSnapshot.decode(frame.payload),
                  let blockID = blockID(for: frame.subID) else { return }
            syncStates[blockID]?.observeViewport(seq: frame.seq)
            if let state = renderStates[blockID] {
                state.apply(snapshot)
                frames.markDirty(blockID)
                panes[blockID]?.viewport.cols = Int(snapshot.size.cols)
                panes[blockID]?.viewport.rows = Int(snapshot.size.rows)
                panes[blockID]?.viewport.cursorStyle = snapshot.cursor.style
                panes[blockID]?.selection = nil
                return
            }
            panes[blockID]?.viewport = KoreTerminalViewport(
                cols: Int(snapshot.size.cols),
                rows: Int(snapshot.size.rows),
                cursorX: Int(snapshot.cursor.x),
                cursorY: Int(snapshot.cursor.y),
                cursorVisible: snapshot.cursor.visible,
                cursorStyle: snapshot.cursor.style,
                modeBits: snapshot.modeBits,
                title: snapshot.title,
                cwd: snapshot.cwd,
                ansi: snapshot.viewportANSI
            )
        case .termData:
            guard let blockID = blockID(for: frame.subID) else { return }
            // Bytes already covered by a snapshot or earlier frame would be
            // replayed twice; the engine must see each byte once.
            guard syncStates[blockID]?.observeData(seq: frame.seq) != false else { return }
            if let state = renderStates[blockID] {
                if state.feed(frame.payload) { frames.markDirty(blockID) }
            } else if let text = String(data: frame.payload, encoding: .utf8) {
                panes[blockID]?.viewport.ansi += text
            }
        case .termResumeAck:
            guard let blockID = blockID(for: frame.subID) else { return }
            // With delta_bytes > 0 the missed bytes follow as TERM_DATA at the
            // same seq; the watermark advances when they are applied.
            let ack = try? JSONDecoder().decode(KoreResumeAck.self, from: frame.payload)
            syncStates[blockID]?.observeResumeAck(seq: frame.seq, deltaBytes: ack?.deltaBytes)
            if let cols = ack?.cols, let rows = ack?.rows {
                panes[blockID]?.viewport.cols = cols
                panes[blockID]?.viewport.rows = rows
                resizeEngine(blockID: blockID, cols: cols, rows: rows)
            }
        case .termEvent:
            guard let decoded = try? KoreTerminalEvent(decoding: frame.payload),
                  let blockID = blockID(for: frame.subID) else { return }
            switch decoded {
            case let .metadata(metadata):
                applyTerminalMetadata(metadata, to: blockID)
            case let .lifecycle(type, _, _):
                if type == "seq_gap" {
                    guard syncStates[blockID]?.observeGap(seq: frame.seq) == true else { break }
                    // The daemon follows a gap with a fresh TERM_VIEWPORT.
                    if let state = renderStates[blockID] {
                        state.resetForGap()
                        frames.markDirty(blockID)
                        panes[blockID]?.selection = nil
                    }
                    panes[blockID]?.viewport.ansi.removeAll()
                    panes[blockID]?.programStatus.clear()
                    panes[blockID]?.progress.clear()
                    panes[blockID]?.lastSemanticPrompt = nil
                    panes[blockID]?.notifications.removeAll()
                } else if type == "child_exited" {
                    panes[blockID]?.programStatus.clear()
                    panes[blockID]?.progress.clear()
                    panes[blockID]?.lastSemanticPrompt = nil
                }
            }
        case .termResize:
            guard let blockID = blockID(for: frame.subID),
                  let size = try? JSONDecoder().decode(PaneSize.self, from: frame.payload) else { return }
            panes[blockID]?.viewport.cols = Int(size.cols)
            panes[blockID]?.viewport.rows = Int(size.rows)
            resizeEngine(blockID: blockID, cols: Int(size.cols), rows: Int(size.rows))
        case .termScrollback:
            guard let chunk = try? JSONDecoder().decode(KoreScrollbackChunk.self, from: frame.payload),
                  let blockID = blockID(for: frame.subID) else { return }
            panes[blockID]?.scrollback.merge(chunk)
            if let state = renderStates[blockID], let lines = panes[blockID]?.scrollback.linesByIndex {
                state.updateServerHistory(lines)
                frames.markDirty(blockID)
            }
        case .pingPong:
            break
        default:
            break
        }
    }

    private func resizeEngine(blockID: String, cols: Int, rows: Int) {
        guard let state = renderStates[blockID], cols > 0, rows > 0,
              cols != state.cols || rows != state.rows else { return }
        state.resize(cols: cols, rows: rows)
        frames.markDirty(blockID)
    }

    private func blockID(for subID: UInt16) -> String? {
        panes.first { $0.value.subID == subID }?.key
    }

    private func applyTerminalMetadata(_ event: KoreTerminalMetadataEvent, to blockID: String) {
        switch event {
        case let .programStatus(record):
            panes[blockID]?.programStatus.apply(record)
        case let .semanticPrompt(prompt):
            panes[blockID]?.lastSemanticPrompt = prompt
            if prompt.kind == .promptStart {
                panes[blockID]?.programStatus.clearWorkingOnPrompt()
            }
        case let .notification(notification):
            panes[blockID]?.notifications.append(
                KoreTerminalNotification(
                    source: notification.source,
                    title: notification.title,
                    body: notification.body
                )
            )
            if panes[blockID]?.notifications.count ?? 0 > 32 {
                panes[blockID]?.notifications.removeFirst(
                    (panes[blockID]?.notifications.count ?? 0) - 32
                )
            }
        case let .progress(progress):
            panes[blockID]?.progress.apply(progress)
        }
    }

    private func handleDisconnect(message: String) {
        guard !intentionalClose, state != .reconnecting else { return }
        pingTask?.cancel()
        pingTask = nil
        layoutRefreshTask?.cancel()
        layoutRefreshTask = nil
        isSocketOpen = false
        lastPingSentAt = nil
        for id in desiredOrder {
            panes[id]?.started = false
        }
        state = .reconnecting
        scheduleReconnect()
    }

    private func replayPendingInput(blockID: String, on socket: KoreWebSocket) {
        guard let pane = panes[blockID], pane.subID != 0 else { return }
        for item in pane.input.pending {
            Task { try? await socket.sendInput(subID: pane.subID, clientSeq: item.clientSeq, bytes: item.bytes) }
        }
    }

    private func scheduleReconnect() {
        guard !intentionalClose else { return }
        reconnectTask?.cancel()
        let delay = min(10.0, 0.5 * pow(2.0, Double(min(attempt, 5)))) * (0.85 + Double.random(in: 0...0.3))
        attempt += 1
        reconnectTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled else { return }
            await self?.openSocket()
        }
    }

    private func startHeartbeat() {
        pingTask?.cancel()
        pingTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 15_000_000_000)
                guard !Task.isCancelled else { return }
                await MainActor.run { [weak self] in
                    guard let self, self.isSocketOpen, case .open = self.state else { return }
                    self.lastPingSentAt = Date()
                    if let socket = self.socket {
                        Task { try? await socket.ping() }
                    }
                }
            }
        }
        lastPingSentAt = Date()
        if let socket { Task { try? await socket.ping() } }
    }

    private func allocateSubID() -> UInt16 {
        var used = Set(desiredBlocks.values)
        if pendingLayoutSubID != 0 { used.insert(pendingLayoutSubID) }
        for _ in 0..<65534 {
            let candidate = nextSubID
            nextSubID = nextSubID == 65534 ? 1 : nextSubID + 1
            if !used.contains(candidate) { return candidate }
        }
        return 0
    }
}

private final class StreamRedirectGuard: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}
