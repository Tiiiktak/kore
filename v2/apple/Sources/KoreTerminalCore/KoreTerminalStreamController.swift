import Foundation
import Combine
import KoreProtocol

public struct KoreTerminalViewport: Equatable, Sendable {
    public var cols: Int = 0
    public var rows: Int = 0
    public var cursorX: Int = 0
    public var cursorY: Int = 0
    public var cursorVisible: Bool = true
    public var cursorStyle: UInt8 = 0
    public var modeBits: UInt32 = 0
    public var title: String = ""
    public var cwd: String = ""
    /// Snapshot plus appended output as one ANSI string. Only filled when
    /// the VT engine is unavailable (`KoreTerminalStreamController.usesEngine`).
    public var ansi: String = ""

    public init() {}
}

/// A pane's slowly changing state: geometry, title, input queue, program
/// status. The per-frame part (grid, selection, scroll position) lives in
/// `KoreTerminalPaneScreen`, so drawing output does not touch this.
public struct KoreTerminalPaneState: Equatable, Sendable {
    public var blockID: String
    public var subID: UInt16
    public var viewport = KoreTerminalViewport()
    public var scrollback = KoreScrollbackState()
    public var input = KoreInputTrackingState()
    public var programStatus = KoreProgramStatusState()
    public var progress = KoreTerminalProgressState()
    public var lastSemanticPrompt: KoreSemanticPromptEvent?
    public var notifications: [KoreTerminalNotification] = []
    /// A subscription for this pane was sent on the current connection.
    public var started = false
    public var paused = false
    public var lastError: String?

    public init(blockID: String, subID: UInt16, input: KoreInputTrackingState = KoreInputTrackingState()) {
        self.blockID = blockID
        self.subID = subID
        self.input = input
    }
}

/// The per-frame part of one engine pane, observed only by the view that
/// draws it. Publishing a grid here invalidates that view alone, not
/// whatever observes `KoreTerminalStreamController.panes`.
@MainActor
public final class KoreTerminalPaneScreen: ObservableObject {
    public let blockID: String
    /// The screen to draw; nil until the first snapshot. Published at most
    /// once per display frame.
    @Published public internal(set) var grid: KoreTerminalGrid?
    /// Selection in `grid` coordinates.
    @Published public internal(set) var selection: KoreGridSelection?
    /// Rows scrolled back into history; 0 follows output.
    @Published public internal(set) var scrollOffset = 0

    init(blockID: String) {
        self.blockID = blockID
    }

    /// An empty screen for a pane that is not tracked yet.
    public static func placeholder(blockID: String) -> KoreTerminalPaneScreen {
        KoreTerminalPaneScreen(blockID: blockID)
    }
}

/// Owns the v2.1 WebSocket lifecycle for one workspace connection: the
/// control handshake and its event stream, the layout tree, the tracked
/// terminal blocks' subscriptions, their output replayed into per-pane VT
/// engines, and input with an at-most-once retry queue keyed by `client_seq`.
///
/// Connection rules (each one a fix for a bug seen on the app path):
/// - Every connection starts with `hello` (`identity` as its `instance_id`,
///   plus the last welcome's reconnect token and the last event `seq`).
///   Nothing else is sent until the daemon's `welcome` arrives.
/// - A welcome that does not replay the event stream (a new client,
///   `replayed: false`, a new `boot_id`) is followed by `session.bootstrap`;
///   a replay continues it. Events keep `sessions` current and refresh the
///   layout tree, which comes from `layoutFetcher` (M2 has no layout event).
/// - A block is subscribed once per connection. Tracking the same set again,
///   an unchanged layout tree, or resuming a pane that is not paused sends
///   nothing.
/// - `client_seq` keeps counting per block for as long as `identity` is used
///   (`clientSeqs`), across pane rebuilds and reconnects, so the daemon's
///   dedup cache never swallows new input.
/// - An `err` or failed request that names no pane, or a method M2 does not
///   implement, never fails the controller: it is kept in `lastControlError`.
/// - No `TERM_INPUT` carries more than `maxInputChunkBytes`, and sequenced
///   input is paced per pane (`maxInFlightInputs`, `maxInFlightBulkInputs`,
///   `maxInFlightInputBytes`), so a large paste can neither exceed the
///   daemon's message limit nor overrun its ack queue and dedup cache.
/// - Positions survive reconnects (resume by `since_seq`) but not a daemon
///   restart (new `boot_id`), a gap, or `session_woken`, which resubscribe
///   for a full snapshot.
///
/// Grids are published into `screen(for:)` at most once per frame of the
/// `KoreFrameScheduler`; `panes` only changes when slow state does.
@MainActor
public final class KoreTerminalStreamController: ObservableObject {
    public enum State: Equatable, Sendable {
        case idle
        case connecting
        case open
        case reconnecting
        case failed(String)
    }

    /// Whether panes are rendered from the VT engine's grid.
    public static let usesEngine = KoreVTEngine.isSupported

    @Published public private(set) var state: State = .idle
    @Published public private(set) var layoutTree: KoreLayoutTree?
    @Published public private(set) var panes: [String: KoreTerminalPaneState] = [:]
    @Published public private(set) var lastBootID: String?
    @Published public private(set) var lastRTTms: Int?
    @Published public private(set) var selectedBlock: String?
    /// The daemon's sessions, from `session.bootstrap` and the event stream.
    @Published public private(set) var sessions: [KoreSessionSummary] = []
    /// The last control-plane error that named no pane; informational.
    @Published public private(set) var lastControlError: String?

    public let identity: KoreClientIdentity
    public let clientKind: String
    /// The control stream's client state across connections.
    public private(set) var control = KoreControlState()
    private let clientSeqs: KoreClientSeqLedger
    private let layoutFetcher: (@Sendable () async throws -> KoreLayoutTree)?
    private var layoutFetchTask: Task<Void, Never>?
    private var layoutFetchAgain = false
    private let makeSocket: () throws -> KoreTerminalSocket
    private let frames: KoreFrameScheduler
    private let reconnectDelay: (Int) -> TimeInterval
    private let heartbeatInterval: TimeInterval
    private let layoutRefreshInterval: TimeInterval
    /// How long a resume ack may wait for its delta before the pane resyncs.
    private let resumeDeltaTimeout: TimeInterval
    private var resumeDeltaTasks: [String: Task<Void, Never>] = [:]
    /// How long after the last width change a pane resubscribes for a
    /// snapshot, so a window drag costs one snapshot, not dozens.
    private let reflowResyncDelay: TimeInterval
    private var reflowTasks: [String: Task<Void, Never>] = [:]
    private lazy var coalescer = KoreFrameCoalescer<String> { [weak self] in self?.frames.requestFrame() }

    // Connection
    private var socket: KoreTerminalSocket?
    private var readerTask: Task<Void, Never>?
    private var reconnectTask: Task<Void, Never>?
    private var pingTask: Task<Void, Never>?
    private var layoutRefreshTask: Task<Void, Never>?
    private var commandTail: Task<Void, Never>?
    private var connectionGeneration: UInt64 = 0
    private var isBound = false
    private var hasBoundOnce = false
    private var intentionalClose = false
    private var attempt = 0
    private var lastPingSentAt: Date?

    // Blocks
    private var trackedOrder: [String] = []
    private var subIDs: [String: UInt16] = [:]
    private var blockForSubID: [UInt16: String] = [:]
    private var streams: [String: KoreTerminalPaneStream] = [:]
    private var screens: [String: KoreTerminalPaneScreen] = [:]
    private var desiredSizes: [String: (cols: Int, rows: Int)] = [:]
    /// Blocks subscribed on the current connection.
    private var subscribed: Set<String> = []
    /// Blocks with a history page request in flight.
    private var historyLoading: Set<String> = []
    private var lastLayoutRevision: UInt64 = 0
    private var nextSubID: UInt16 = 1
    private var nextControlCallID: UInt64 = 1
    private var pendingControlCalls: [String: CheckedContinuation<KoreControlResponse, Error>] = [:]

    // Test hooks.
    /// Acks for these `client_seq`s are ignored, as if they were lost.
    var ignoredInputAcks: Set<UInt64> = []
    /// Connections opened so far.
    private(set) var connectionsOpened = 0
    /// Sees every event of the current connection before it is handled.
    var onEvent: ((KoreWebSocketEvent) -> Void)?
    /// Sees the control events applied from the event stream and the
    /// bootstrap (empty after a bootstrap that released none), so a v2.1
    /// client can re-read `session.view` when a revision may have moved.
    public var onControlEvents: (([KoreControlEvent]) -> Void)?
    /// Sees every pane frame with the stream's verdict on it.
    var onUpdate: ((String, BinaryFrame, KoreTerminalPaneStream.Update) -> Void)?

    public init(identity: KoreClientIdentity,
                clientKind: String,
                frameScheduler: KoreFrameScheduler? = nil,
                reconnectDelay: @escaping (Int) -> TimeInterval = KoreTerminalStreamController.defaultReconnectDelay,
                heartbeatInterval: TimeInterval = 15,
                layoutRefreshInterval: TimeInterval = 15,
                resumeDeltaTimeout: TimeInterval = 3,
                reflowResyncDelay: TimeInterval = 0.25,
                clientSeqs: KoreClientSeqLedger = KoreClientSeqLedger(),
                layoutFetcher: (@Sendable () async throws -> KoreLayoutTree)? = nil,
                makeSocket: @escaping () throws -> KoreTerminalSocket) {
        self.identity = identity
        self.clientKind = clientKind
        self.clientSeqs = clientSeqs
        self.layoutFetcher = layoutFetcher
        let frameScheduler = frameScheduler ?? KoreMainQueueFrameScheduler()
        self.frames = frameScheduler
        self.reconnectDelay = reconnectDelay
        self.heartbeatInterval = heartbeatInterval
        self.layoutRefreshInterval = layoutRefreshInterval
        self.resumeDeltaTimeout = resumeDeltaTimeout
        self.reflowResyncDelay = reflowResyncDelay
        self.makeSocket = makeSocket
        frameScheduler.onFrame = { [weak self] in self?.publishFrame() }
    }

    /// Connects with `KoreWebSocket` over `session` and reads the layout
    /// tree over REST. `client_seq` counters are the process-wide ones, so
    /// pass `KoreClientIdentity.process(kind:)` or an identity no other
    /// controller of this process uses with another ledger.
    ///
    /// `readsLayoutTree: false` is for v2.1 clients, which read
    /// `session.view` themselves (`onControlEvents`) and never the v2.0
    /// host layout tree.
    public convenience init(endpoint: KoreEndpoint, identity: KoreClientIdentity, clientKind: String,
                            session: URLSession, frameScheduler: KoreFrameScheduler? = nil,
                            readsLayoutTree: Bool = true) {
        let resources = KoreResources(http: KoreHTTPClient(endpoint: endpoint, session: session))
        var fetcher: (@Sendable () async throws -> KoreLayoutTree)?
        if readsLayoutTree {
            fetcher = { @Sendable in try await resources.layoutTree() }
        }
        self.init(identity: identity, clientKind: clientKind, frameScheduler: frameScheduler,
                  clientSeqs: .process, layoutFetcher: fetcher) {
            try KoreWebSocket(endpoint: endpoint, session: session)
        }
    }

    nonisolated public static func defaultReconnectDelay(_ attempt: Int) -> TimeInterval {
        min(10.0, 0.5 * pow(2.0, Double(min(attempt, 5)))) * (0.85 + Double.random(in: 0...0.3))
    }

    deinit {
        readerTask?.cancel()
        reconnectTask?.cancel()
        pingTask?.cancel()
        layoutRefreshTask?.cancel()
        layoutFetchTask?.cancel()
    }

    // MARK: - Lifecycle

    public func start() {
        guard case .idle = state else { return }
        intentionalClose = false
        Task { await openSocket() }
    }

    public func stop() {
        intentionalClose = true
        connectionGeneration &+= 1
        tearDownConnection()
        frames.invalidate()
        coalescer.removeAll()
        resumeDeltaTasks.values.forEach { $0.cancel() }
        resumeDeltaTasks.removeAll()
        reflowTasks.values.forEach { $0.cancel() }
        reflowTasks.removeAll()
        inputRetryTasks.values.forEach { $0.cancel() }
        inputRetryTasks.removeAll()
        inputRetryAttempts.removeAll()
        layoutFetchTask?.cancel()
        layoutFetchTask = nil
        layoutFetchAgain = false
        hasBoundOnce = false
        state = .idle
    }

    /// Reconnects from scratch: a new control client, and every tracked
    /// pane takes a full snapshot. Tracking, sizes, pending input and
    /// `client_seq` counters are kept, and so is the daemon's boot ID:
    /// pending input is only replayed into the same boot, whose dedup cache
    /// knows it.
    public func restart() {
        stop()
        intentionalClose = false
        attempt = 0
        lastRTTms = nil
        layoutTree = nil
        lastLayoutRevision = 0
        control.forgetClient()
        sessions = []
        for id in trackedOrder {
            streams[id]?.restart()
            panes[id]?.scrollback.reset()
            screens[id]?.selection = nil
        }
        Task { await openSocket() }
    }

    // MARK: - Tracking

    /// Sets the terminal blocks mirrored on this connection. Blocks added are
    /// subscribed; blocks removed are unsubscribed and their state dropped
    /// (except the `client_seq` counter). The same set again does nothing.
    public func setTrackedBlocks(_ blockIDs: [String]) {
        var seen = Set<String>()
        let next = blockIDs.filter { !$0.isEmpty && seen.insert($0).inserted }
        guard next != trackedOrder else { return }
        let nextSet = Set(next)
        for id in trackedOrder where !nextSet.contains(id) {
            if subscribed.contains(id) {
                enqueue { try await $0.unsubscribeTerminal(id: id) }
            }
            if let subID = subIDs.removeValue(forKey: id) { blockForSubID.removeValue(forKey: subID) }
            subscribed.remove(id)
            historyLoading.remove(id)
            streams.removeValue(forKey: id)
            screens.removeValue(forKey: id)
            reflowTasks.removeValue(forKey: id)?.cancel()
            desiredSizes.removeValue(forKey: id)
            cancelInputRetry(id)
            panes.removeValue(forKey: id)
            coalescer.remove(id)
            if selectedBlock == id { selectedBlock = nil }
        }
        let added = next.filter { subIDs[$0] == nil }
        trackedOrder = next
        for id in added {
            let subID = allocateSubID()
            subIDs[id] = subID
            blockForSubID[subID] = id
            panes[id] = KoreTerminalPaneState(blockID: id, subID: subID,
                                              input: KoreInputTrackingState(nextClientSeq: clientSeqs.nextClientSeq(instanceID: identity.clientID, blockID: id)))
            streams[id] = KoreTerminalPaneStream(render: Self.usesEngine ? KoreTerminalPaneRenderState() : nil)
            screens[id] = KoreTerminalPaneScreen(blockID: id)
            if isBound { subscribe(id) }
        }
    }

    public var trackedBlocks: [String] { trackedOrder }

    /// Selects a pane and moves it to the daemon's priority tier.
    public func select(block id: String?) {
        guard id != selectedBlock else { return }
        selectedBlock = id
        guard let id, subscribed.contains(id) else { return }
        enqueue { try await $0.focusTerminal(id: id) }
    }

    // MARK: - Input and geometry

    /// Largest payload of one `TERM_INPUT` frame. The daemon and the relay
    /// close a connection on a WebSocket message above 4 MiB, so larger
    /// input is split into chunks of this size.
    nonisolated public static let maxInputChunkBytes = 64 * 1024
    /// Sequenced input items sent and not yet acknowledged, per pane. The
    /// daemon keeps at most 256 critical-tier acks and 512 dedup sequences.
    nonisolated public static let maxInFlightInputs = 256
    /// In-flight items before another paste chunk is sent.
    nonisolated public static let maxInFlightBulkInputs = 64
    /// Unacknowledged input bytes per pane (the shim's PTY buffer is 4 MiB).
    nonisolated public static let maxInFlightInputBytes = 1024 * 1024
    /// Backlog (in flight plus queued) at which key repeats and releases
    /// stop taking `client_seq`s; see `sendKey`.
    nonisolated public static let keyEventLowWater = 64

    nonisolated static let inputWindow = KoreInputWindow(maxInFlight: maxInFlightInputs,
                                             maxBulkInFlight: maxInFlightBulkInputs,
                                             maxInFlightBytes: maxInFlightInputBytes)

    /// Sends terminal input. `sequenced: true` uses the at-most-once retry
    /// queue (replayed after a reconnect until acknowledged); `false` is
    /// fire-and-forget (`client_seq` 0).
    ///
    /// Sequenced input joins the pane's send queue and goes out in order,
    /// at most `maxInFlightInputs` items and `maxInFlightInputBytes` bytes
    /// unacknowledged; a payload above `maxInputChunkBytes` is split on
    /// UTF-8 boundaries and paced like a paste. Fire-and-forget input is
    /// sent at once, so it is refused (false, nothing sent) when it is above
    /// `maxInputChunkBytes`, or while sequenced input waits in the queue,
    /// which it would otherwise overtake (landing inside a paste).
    @discardableResult
    public func sendInput(blockID: String, bytes: Data, sequenced: Bool = true) -> Bool {
        if sequenced {
            let chunks = bytes.count > Self.maxInputChunkBytes
                ? KoreInputTrackingState.splitUTF8(bytes, maxBytes: Self.maxInputChunkBytes) : [bytes]
            return queueInput(blockID: blockID, chunks: chunks, bulk: chunks.count > 1)
        }
        guard bytes.count <= Self.maxInputChunkBytes, let pane = panes[blockID], pane.input.outgoing.isEmpty,
              beginInput(blockID: blockID) else { return false }
        let subID = pane.subID
        enqueue { try await $0.sendTerminalInput(subID: subID, clientSeq: 0, bytes: bytes) }
        return true
    }

    /// Whether `blockID` can take input now. Typing returns a scrolled-back
    /// view to the live screen.
    private func beginInput(blockID: String) -> Bool {
        guard panes[blockID] != nil, isBound, subscribed.contains(blockID) else { return false }
        if let render = streams[blockID]?.render, render.scrollToBottom() {
            coalescer.markDirty(blockID)
        }
        return true
    }

    /// Adds sequenced chunks, each at most `maxInputChunkBytes`, to the end
    /// of the pane's send queue and sends what the window allows.
    private func queueInput(blockID: String, chunks: [Data], bulk: Bool) -> Bool {
        guard !chunks.isEmpty, beginInput(blockID: blockID), var pane = panes[blockID] else { return false }
        for chunk in chunks { pane.input.queue(chunk, bulk: bulk) }
        panes[blockID] = pane
        pumpInput(blockID)
        return true
    }

    /// Sends queued input of a subscribed pane while the window allows.
    /// Called after queueing, after an ack frees room, and after a
    /// (re)subscribe has replayed what was in flight.
    private func pumpInput(_ id: String) {
        guard isBound, subscribed.contains(id), var pane = panes[id], !pane.input.outgoing.isEmpty else { return }
        let items = pane.input.takeSendable(window: Self.inputWindow)
        guard !items.isEmpty else { return }
        clientSeqs.reserve(upTo: pane.input.nextClientSeq, instanceID: identity.clientID, blockID: id)
        panes[id] = pane
        let subID = pane.subID
        enqueue { socket in
            for item in items {
                try await socket.sendTerminalInput(subID: subID, clientSeq: item.clientSeq, bytes: item.bytes)
            }
        }
    }

    /// Sequenced input items sent and not yet acknowledged.
    public func inFlightInputCount(blockID: String) -> Int { panes[blockID]?.input.pending.count ?? 0 }

    /// How long to wait before sending `in_flight` input again; doubles per
    /// attempt up to `inputRetryMaxDelay`, and starts over once every item
    /// answered `in_flight` has a final answer.
    nonisolated static let inputRetryDelay: Duration = .milliseconds(100)
    nonisolated static let inputRetryMaxDelay: Duration = .seconds(5)
    private var inputRetryTasks: [String: Task<Void, Never>] = [:]
    private var inputRetryAttempts: [String: Int] = [:]

    /// The delay before retry number `attempt` (0 based).
    nonisolated static func inputRetryDelay(attempt: Int) -> Duration {
        min(inputRetryDelay * (1 << min(attempt, 10)), inputRetryMaxDelay)
    }

    /// Retries go out on this timer only. An ack on this connection is not
    /// a sign the original finished: in the case `in_flight` exists for, the
    /// original is on another connection (an old half-open socket) whose
    /// ack never arrives here, and resending on every ack would put the
    /// whole waiting set on the wire per keystroke.
    private func scheduleInputRetry(_ id: String) {
        guard inputRetryTasks[id] == nil else { return }
        let attempt = inputRetryAttempts[id, default: 0]
        inputRetryAttempts[id] = attempt + 1
        let delay = Self.inputRetryDelay(attempt: attempt)
        inputRetryTasks[id] = Task { [weak self] in
            try? await Task.sleep(for: delay)
            guard !Task.isCancelled, let self else { return }
            self.inputRetryTasks[id] = nil
            guard var pane = self.panes[id] else { return }
            let items = pane.input.takeRetries()
            self.panes[id] = pane
            self.resend(items, on: id)
        }
    }

    /// Drops a pane's retry timer and backoff.
    private func cancelInputRetry(_ id: String) {
        inputRetryTasks.removeValue(forKey: id)?.cancel()
        inputRetryAttempts[id] = nil
    }

    private func resend(_ items: [KorePendingInput], on id: String) {
        guard !items.isEmpty, isBound, subscribed.contains(id), let subID = panes[id]?.subID else {
            // Not subscribed: the next subscribe replays everything pending.
            return
        }
        enqueue { socket in
            for item in items {
                try await socket.sendTerminalInput(subID: subID, clientSeq: item.clientSeq, bytes: item.bytes)
            }
        }
    }

    /// Bytes of sequenced input sent and not yet acknowledged.
    public func inFlightInputBytes(blockID: String) -> Int { panes[blockID]?.input.inFlightBytes ?? 0 }

    /// Sequenced input items waiting for room in the window.
    public func queuedInputCount(blockID: String) -> Int { panes[blockID]?.input.outgoing.count ?? 0 }

    /// Bytes of sequenced input waiting for room in the window.
    public func queuedInputBytes(blockID: String) -> Int { panes[blockID]?.input.queuedBytes ?? 0 }

    public func sendText(_ text: String, blockID: String) {
        sendInput(blockID: blockID, bytes: Data(text.utf8))
    }

    /// The size a pane's view fits. Sent as this client's size request
    /// (`TERM_RESIZE`) now and again whenever the block is subscribed. Pass
    /// `force: true` to send it again even when `(cols, rows)` matches the
    /// last report (a pane visible again after another client resized it).
    public func reportViewportSize(blockID: String, cols: Int, rows: Int, force: Bool = false) {
        guard cols > 0, rows > 0, let subID = panes[blockID]?.subID else { return }
        if !force, let current = desiredSizes[blockID], current == (cols, rows) { return }
        desiredSizes[blockID] = (cols, rows)
        guard subscribed.contains(blockID) else { return }
        enqueue { try await $0.requestSize(subID: subID, cols: UInt16(clamping: cols), rows: UInt16(clamping: rows)) }
    }

    /// Clears the cached desired size for `blockID` so future reconnects or
    /// resubscribes do not re-send a size for a pane that is no longer visible.
    public func releaseViewportSize(blockID: String) {
        desiredSizes.removeValue(forKey: blockID)
    }

    // MARK: - History

    /// Requests the next older page of daemon history for a pane. One request
    /// per pane is in flight at a time.
    public func loadScrollback(blockID: String, count: Int = 200) {
        guard panes[blockID] != nil, let subID = subIDs[blockID], subscribed.contains(blockID),
              !historyLoading.contains(blockID) else { return }
        let beforeLine: Int?
        let epoch: UInt64?
        if let render = streams[blockID]?.render {
            // Pages end where the engine's own scrollback begins.
            guard let line = render.nextHistoryRequestLine else { return }
            beforeLine = line
            epoch = render.historyEpoch
        } else {
            guard let line = panes[blockID]?.scrollback.beginLoadPage(count: count) else { return }
            beforeLine = line
            epoch = panes[blockID]?.scrollback.epoch
        }
        historyLoading.insert(blockID)
        enqueue { try await $0.requestHistory(subID: subID, beforeLine: beforeLine, count: count, epoch: epoch) }
    }

    // MARK: - Pause

    public func pause(blockID: String) {
        guard panes[blockID]?.paused == false else { return }
        panes[blockID]?.paused = true
        guard subscribed.contains(blockID) else { return }
        enqueue { try await $0.pauseTerminal(id: blockID) }
    }

    /// Resumes a paused pane; does nothing for one that is not paused.
    public func resume(blockID: String) {
        guard panes[blockID]?.paused == true, let stream = streams[blockID] else { return }
        panes[blockID]?.paused = false
        guard subscribed.contains(blockID) else { return }
        if stream.needsFullSnapshot {
            // A resume continues a screen; with none, subscribe for a snapshot.
            subscribe(blockID, resync: true)
        } else {
            // The daemon answers a resume like a subscribe: ack or snapshot.
            stream.beginAttach()
            let since = stream.resumeSinceSeq
            enqueue { try await $0.resumeTerminal(id: blockID, sinceSeq: since) }
        }
    }

    // MARK: - Keyboard, text and paste

    /// Encodes a key with the pane's engine (or, without one, from the
    /// daemon's mode bits) and sends it. Returns false when the key sends
    /// nothing in the current modes, or nothing could be sent.
    ///
    /// Anything that reaches the program as input (text, a legacy repeat,
    /// which encodes like a press, a text key's report under kitty
    /// report-all, committed IME text) and every release is
    /// sequenced and never dropped; under a backlog it waits in the send
    /// queue. Only a kitty repeat *report* (event type 2, sent because the
    /// program asked for report-events) is disposable: a held key can make
    /// these faster than a stalled connection acks, so once the pane's
    /// backlog reaches `keyEventLowWater` they stop taking `client_seq`s.
    /// With nothing queued one goes out fire-and-forget, which keeps its
    /// order; with input queued it is dropped (the next repeat or the
    /// release reports the same key).
    @discardableResult
    public func sendKey(blockID: String, _ event: KoreKeyEvent, optionAsAlt: KoreOptionAsAlt = .none) -> Bool {
        let bytes = encodeKey(blockID: blockID, event, optionAsAlt: optionAsAlt)
        guard !bytes.isEmpty else { return false }
        // Under report-all (flag 8) a text key is a CSI report too, and the
        // program inserts its text, so only keys without text qualify.
        if event.action == .repeat, event.key != .unidentified, event.text.isEmpty, Self.isKittyRepeatReport(bytes),
           let input = panes[blockID]?.input, input.backlog >= Self.keyEventLowWater {
            guard input.outgoing.isEmpty else { return false }
            return sendInput(blockID: blockID, bytes: bytes, sequenced: false)
        }
        return sendInput(blockID: blockID, bytes: bytes)
    }

    /// Whether `bytes` is one kitty keyboard CSI whose event type is repeat
    /// (`CSI code;mods:2[;text] final`), as opposed to text.
    nonisolated static func isKittyRepeatReport(_ bytes: Data) -> Bool {
        let b = [UInt8](bytes)
        guard b.count >= 4, b[0] == 0x1B, b[1] == UInt8(ascii: "["),
              let final = b.last, (0x40...0x7E).contains(final) else { return false }
        let params = b[2..<(b.count - 1)]
        guard params.allSatisfy({ (0x30...0x3F).contains($0) }) else { return false }
        let fields = params.split(separator: UInt8(ascii: ";"), omittingEmptySubsequences: false)
        guard fields.count >= 2 else { return false }
        let sub = fields[1].split(separator: UInt8(ascii: ":"), omittingEmptySubsequences: false)
        return sub.count >= 2 && Array(sub[1]) == [UInt8(ascii: "2")]
    }

    /// The bytes `sendKey` would send.
    public func encodeKey(blockID: String, _ event: KoreKeyEvent, optionAsAlt: KoreOptionAsAlt = .none) -> Data {
        if let engine = streams[blockID]?.render?.engine {
            return engine.encodeKey(event, optionAsAlt: optionAsAlt)
        }
        let options = KoreKeyEncoderOptions(modeBits: panes[blockID]?.viewport.modeBits ?? 0)
        return KoreKeyEncoder(options: options, optionAsAlt: optionAsAlt).encode(event)
    }

    /// Committed text from the keyboard or an input method, sent as typed
    /// (never as a paste, matching Ghostty).
    @discardableResult
    public func sendTextInput(blockID: String, _ text: String) -> Bool {
        guard !text.isEmpty else { return false }
        return sendInput(blockID: blockID, bytes: Data(text.utf8))
    }

    /// Clipboard text: control bytes neutralised and framed as a
    /// bracketed paste when the program enabled mode 2004. The encoded
    /// paste is split into sequenced chunks of at most `maxInputChunkBytes`
    /// on UTF-8 boundaries (the start marker is in the first, the end marker
    /// in the last) and paced: at most `maxInFlightBulkInputs` chunks and
    /// `maxInFlightInputBytes` bytes are unacknowledged at once. Input sent
    /// after it queues behind the remaining chunks.
    @discardableResult
    public func sendPaste(blockID: String, _ text: String) -> Bool {
        guard !text.isEmpty else { return false }
        let chunks = KoreInputTrackingState.splitUTF8(encodePaste(blockID: blockID, text), maxBytes: Self.maxInputChunkBytes)
        return queueInput(blockID: blockID, chunks: chunks, bulk: true)
    }

    /// The bytes `sendPaste` would send.
    public func encodePaste(blockID: String, _ text: String) -> Data {
        if let engine = streams[blockID]?.render?.engine { return engine.encodePaste(text) }
        let bracketed = (panes[blockID]?.viewport.modeBits ?? 0) & KoreTerminalMode.bracketedPaste != 0
        return KoreTerminalPaste.encode(text, bracketed: bracketed)
    }

    /// Where the cursor is drawn: the published grid's cursor cell, or the
    /// viewport's for panes without an engine. Nil for an unknown pane.
    public func cursorCell(blockID: String) -> KoreGridPoint? {
        // The engine's cursor is on the live screen even while the view is
        // scrolled back, where a published grid's cursor is not.
        if let engine = streams[blockID]?.render?.engine {
            let cursor = engine.cursorPosition
            return KoreGridPoint(row: cursor.row, col: cursor.col)
        }
        if let cursor = screens[blockID]?.grid?.cursor { return KoreGridPoint(row: cursor.row, col: cursor.col) }
        guard let viewport = panes[blockID]?.viewport else { return nil }
        return KoreGridPoint(row: viewport.cursorY, col: viewport.cursorX)
    }

    /// Columns of the pane's screen, for laying out a preedit.
    public func gridColumns(blockID: String) -> Int? {
        if let render = streams[blockID]?.render { return render.cols }
        let cols = panes[blockID]?.viewport.cols ?? 0
        return cols > 0 ? cols : nil
    }

    /// Whether pasting `text` into the pane needs the person's go-ahead,
    /// by Ghostty's rule (`KoreTerminalPaste.needsConfirmation`).
    public func pasteNeedsConfirmation(blockID: String, _ text: String) -> Bool {
        let bracketed: Bool
        if let engine = streams[blockID]?.render?.engine {
            bracketed = engine.modeBits & KoreTerminalMode.bracketedPaste != 0
        } else {
            bracketed = (panes[blockID]?.viewport.modeBits ?? 0) & KoreTerminalMode.bracketedPaste != 0
        }
        return KoreTerminalPaste.needsConfirmation(text, bracketed: bracketed)
    }

    // MARK: - Mouse (engine panes)

    /// Whether clicks on the pane go to the program: it enabled mouse
    /// tracking, and the view shows the live screen (rows scrolled back
    /// into history are never reported).
    public func reportsMouse(blockID: String) -> Bool {
        guard let render = streams[blockID]?.render else { return false }
        return render.scrollOffset == 0 && render.engine.reportsMouse
    }

    /// Encodes a mouse event at a cell of the published grid with the
    /// engine's mouse encoder and sends it. Returns false when nothing was
    /// sent (mouse not reported, or the mode ignores this event). Mouse
    /// reports go fire-and-forget, so while a paste is still queued they are
    /// refused rather than landing inside it: clicks and wheel steps during a
    /// large paste are dropped.
    @discardableResult
    public func sendMouse(blockID: String, _ action: KoreMouseAction, button: KoreMouseButton?, cell: KoreGridPoint,
                          modifiers: KoreMouseModifiers = [], buttonsHeld: Bool = false) -> Bool {
        guard reportsMouse(blockID: blockID), let engine = streams[blockID]?.render?.engine else { return false }
        let bytes = engine.encodeMouse(action, button: button, cell: cell, modifiers: modifiers, buttonsHeld: buttonsHeld)
        guard !bytes.isEmpty else { return false }
        return sendInput(blockID: blockID, bytes: bytes, sequenced: false)
    }

    /// Wheel input of `lines` notches (positive is toward older output).
    /// On the live screen the program gets wheel reports, or arrow keys on
    /// the alternate screen (for less and man); otherwise the view scrolls.
    public func wheel(blockID: String, lines: Int, cell: KoreGridPoint, modifiers: KoreMouseModifiers = []) {
        guard lines != 0, let render = streams[blockID]?.render else { return }
        if render.scrollOffset == 0, let bytes = render.engine.encodeWheel(lines: lines, cell: cell, modifiers: modifiers) {
            if !bytes.isEmpty { sendInput(blockID: blockID, bytes: bytes, sequenced: false) }
            return
        }
        scroll(blockID: blockID, lines: lines)
    }

    /// Whether `wheel` would do anything: the view has history to scroll,
    /// or the program takes wheel reports or arrow keys.
    public func acceptsWheel(blockID: String) -> Bool {
        guard let render = streams[blockID]?.render else { return false }
        return render.maxScrollOffset > 0 || render.engine.encodeWheel(lines: 0, cell: KoreGridPoint(row: 0, col: 0), modifiers: []) != nil
    }

    // MARK: - Scrolling and selection (engine panes)

    public func scroll(blockID: String, lines: Int) {
        guard let render = streams[blockID]?.render else { return }
        if render.scroll(by: lines) { coalescer.markDirty(blockID) }
        if lines > 0, render.needsOlderHistory { loadScrollback(blockID: blockID) }
    }

    public func scrollToBottom(blockID: String) {
        guard let render = streams[blockID]?.render, render.scrollToBottom() else { return }
        coalescer.markDirty(blockID)
    }

    /// `granularity` `.word` and `.line` are double and triple click.
    public func beginSelection(blockID: String, at point: KoreGridPoint, rectangular: Bool,
                               granularity: KoreTerminalPaneRenderState.SelectionGranularity = .cell) {
        guard let render = streams[blockID]?.render else { return }
        render.beginSelection(at: point, rectangular: rectangular, granularity: granularity)
        setSelection(render.selection, for: blockID)
    }

    public func selectAll(blockID: String) {
        guard let render = streams[blockID]?.render else { return }
        render.selectAll()
        setSelection(render.selection, for: blockID)
        coalescer.markDirty(blockID)
    }

    /// One autoscroll step of a selection drag held past the grid's top or
    /// bottom edge. Returns false when there is nothing to scroll.
    @discardableResult
    public func autoscrollSelection(blockID: String, toward point: KoreGridPoint) -> Bool {
        guard let render = streams[blockID]?.render, render.autoscrollSelection(toward: point) else { return false }
        setSelection(render.selection, for: blockID)
        coalescer.markDirty(blockID)
        if point.row < 0, render.needsOlderHistory { loadScrollback(blockID: blockID) }
        return true
    }

    public func extendSelection(blockID: String, to point: KoreGridPoint) {
        guard let render = streams[blockID]?.render else { return }
        render.extendSelection(to: point)
        setSelection(render.selection, for: blockID)
    }

    public func clearSelection(blockID: String) {
        guard let render = streams[blockID]?.render else { return }
        render.clearSelection()
        setSelection(nil, for: blockID)
    }

    public func selectedText(blockID: String) -> String? {
        streams[blockID]?.render?.selectedText()
    }

    /// Sends DEC focus reporting (`\e[I` / `\e[O`) when mode 1004 is enabled
    /// on the pane's VT engine (or viewport mode bits).
    @discardableResult
    public func sendFocus(blockID: String, focused: Bool) -> Bool {
        let enabled: Bool
        if let engine = streams[blockID]?.render?.engine {
            enabled = engine.focusReportingEnabled
        } else {
            enabled = ((panes[blockID]?.viewport.modeBits ?? 0) & KoreTerminalMode.focusEvents) != 0
        }
        guard enabled else { return false }
        let seq = focused ? "\u{1B}[I" : "\u{1B}[O"
        return sendInput(blockID: blockID, bytes: Data(seq.utf8), sequenced: false)
    }

    /// Resets the local VT engine and clears cached scrollback/selection for `blockID`.
    public func resetLocalTerminal(blockID: String) {
        if let render = streams[blockID]?.render {
            render.resetTerminal()
            screens[blockID]?.selection = nil
            screens[blockID]?.scrollOffset = 0
            coalescer.markDirty(blockID)
        }
        panes[blockID]?.viewport.ansi.removeAll()
        panes[blockID]?.scrollback.reset()
        panes[blockID]?.programStatus.clear()
        panes[blockID]?.progress.clear()
    }

    public func searchMatches(blockID: String, query: String, caseSensitive: Bool = false) -> [KoreTerminalPaneRenderState.SearchMatch] {
        streams[blockID]?.render?.searchMatches(for: query, caseSensitive: caseSensitive) ?? []
    }

    public func scrollToDocumentRow(blockID: String, row: Int) {
        guard let render = streams[blockID]?.render else { return }
        if render.scrollToDocumentRow(row) {
            coalescer.markDirty(blockID)
        }
    }

    public func visibleFindHighlights(blockID: String, matches: [KoreTerminalPaneRenderState.SearchMatch],
                                      currentIndex: Int?) -> [KoreFindHighlight] {
        streams[blockID]?.render?.visibleFindHighlights(for: matches, currentIndex: currentIndex) ?? []
    }

    public func hyperlink(at point: KoreGridPoint, blockID: String) -> KoreHoveredLink? {
        streams[blockID]?.render?.hyperlink(at: point)
    }

    /// Calls a control-plane method over the live WebSocket (`t: "request"`),
    /// required by daemon methods marked `WsOnly` (`client.undo_close`,
    /// `focus_history.reverse`, etc.).
    public func callControl(method: String, payload: [String: KoreJSONValue] = [:]) async throws -> KoreControlResponse {
        guard isBound, let socket else { throw KoreWebSocketError.notStarted }
        let id = "rpc-\(nextControlCallID)"
        nextControlCallID &+= 1
        let data = try JSONEncoder().encode(KoreJSONValue.object(payload))
        let request = KoreControlRequest(id: id, method: method, payload: data)
        return try await withCheckedThrowingContinuation { continuation in
            pendingControlCalls[id] = continuation
            Task {
                do {
                    try await socket.sendRequest(request)
                } catch {
                    if let pending = self.pendingControlCalls.removeValue(forKey: id) {
                        pending.resume(throwing: error)
                    }
                }
            }
        }
    }

    /// The pane's engine state, for tests and diagnostics.
    public func renderState(for blockID: String) -> KoreTerminalPaneRenderState? {
        streams[blockID]?.render
    }

    public func paneStream(for blockID: String) -> KoreTerminalPaneStream? {
        streams[blockID]
    }

    /// The per-frame state of a tracked pane, for the view that draws it.
    public func screen(for blockID: String) -> KoreTerminalPaneScreen? {
        screens[blockID]
    }

    private func setSelection(_ selection: KoreGridSelection?, for blockID: String) {
        if let screen = screens[blockID], screen.selection != selection { screen.selection = selection }
    }

    // MARK: - Publishing

    /// Publishes the grids of panes that changed since the last frame.
    /// Called by the frame scheduler; tests may call it directly.
    /// Grids go to each pane's `KoreTerminalPaneScreen`; `panes` is only
    /// republished when a title, working directory or mode changed.
    public func publishFrame() {
        let ids = coalescer.takeFrame()
        guard !ids.isEmpty else { return }
        var updated = panes
        var changed = false
        for id in ids {
            guard let render = streams[id]?.render, let screen = screens[id], var viewport = updated[id]?.viewport
            else { continue }
            if let grid = render.publish() {
                screen.grid = grid
                // The engine's modes drive input encoding (cursor keys,
                // bracketed paste, mouse reporting).
                if viewport.title != grid.title || viewport.cwd != grid.cwd || viewport.modeBits != grid.modeBits {
                    viewport.title = grid.title
                    viewport.cwd = grid.cwd
                    viewport.modeBits = grid.modeBits
                    updated[id]?.viewport = viewport
                    changed = true
                }
            }
            if screen.selection != render.selection { screen.selection = render.selection }
            if screen.scrollOffset != render.scrollOffset { screen.scrollOffset = render.scrollOffset }
        }
        if changed { panes = updated }
    }

    // MARK: - Connection

    private func openSocket() async {
        connectionGeneration &+= 1
        let generation = connectionGeneration
        tearDownConnection()
        state = hasBoundOnce ? .reconnecting : .connecting
        do {
            let socket = try makeSocket()
            self.socket = socket
            connectionsOpened += 1
            let events = try await socket.openEvents(hello: control.hello(client: helloClient))
            guard generation == connectionGeneration else { await socket.closeConnection(); return }
            readerTask = Task { [weak self] in
                await self?.consume(events, generation: generation)
            }
        } catch {
            guard generation == connectionGeneration else { return }
            state = .failed(error.localizedDescription)
            scheduleReconnect()
        }
    }

    private func consume(_ events: AsyncThrowingStream<KoreWebSocketEvent, Error>, generation: UInt64) async {
        var failure: String?
        do {
            for try await event in events {
                guard generation == connectionGeneration else { return }
                onEvent?(event)
                switch event {
                case let .welcome(welcome): handleWelcome(welcome)
                case let .text(text): handleText(text)
                case let .binary(data): handleBinary(data)
                }
            }
        } catch {
            failure = error.localizedDescription
        }
        guard generation == connectionGeneration, !Task.isCancelled else { return }
        handleDisconnect(message: failure ?? "connection closed")
    }

    /// What this app says about itself in `hello`.
    private var helloClient: KoreControlHello.Client {
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        return KoreControlHello.Client(clientKind: clientKind, name: "kore-apple", version: version,
                                       instanceID: identity.clientID)
    }

    private func handleWelcome(_ welcome: KoreControlWelcome) {
        guard !isBound else { return }
        let outcome = control.observe(welcome: welcome)
        isBound = true
        hasBoundOnce = true
        attempt = 0
        state = .open
        lastBootID = welcome.bootID

        if outcome.bootChanged {
            // The daemon's streams and dedup cache are gone with its boot
            // (PROTOCOL_V2.md §2.1.1): drop unacked input, never retry it.
            for id in trackedOrder {
                streams[id]?.restart()
                if streams[id]?.needsPublish == true { coalescer.markDirty(id) }
                panes[id]?.input.discardPending(reason: "daemon_restarted")
                cancelInputRetry(id)
                screens[id]?.selection = nil
                panes[id]?.viewport = KoreTerminalViewport()
                panes[id]?.scrollback.reset()
                panes[id]?.programStatus.clear()
                panes[id]?.progress.clear()
                panes[id]?.lastSemanticPrompt = nil
                panes[id]?.notifications.removeAll()
            }
            lastLayoutRevision = 0
        }
        if sessions != control.sessions { sessions = control.sessions }

        // The first request on a connection that does not continue the
        // event stream; a replay sends it again only if it never answered.
        if outcome.needsBootstrap {
            let request = control.beginBootstrap()
            enqueue { try await $0.sendRequest(request) }
        }
        startHeartbeat()
        refreshLayout()
        scheduleLayoutRefresh()
        for id in trackedOrder where !subscribed.contains(id) {
            // A pane whose history waits for a snapshot (a reflow resubscribe
            // was pending when the connection dropped) takes one now
            // instead of resuming.
            subscribe(id, resync: streams[id]?.render?.historyAvailable == false)
        }
    }

    /// Sends `sub` for a block on the current connection, then its size,
    /// the input in flight (same `client_seq`s) and focus, then as much
    /// queued input as the window allows.
    private func subscribe(_ id: String, resync: Bool = false, sendSize: Bool = true) {
        guard isBound, let subID = subIDs[id], let stream = streams[id] else { return }
        if resync { stream.beginResync() }
        stream.beginAttach()
        let since = stream.resumeSinceSeq
        subscribed.insert(id)
        panes[id]?.started = true
        panes[id]?.paused = false
        let size = desiredSizes[id]
        // The replay below sends every pending item again, so retries from
        // the last connection have nothing left to do.
        panes[id]?.input.clearRetries()
        cancelInputRetry(id)
        let pending = panes[id]?.input.pending ?? []
        let focus = selectedBlock == id
        enqueue { socket in
            try await socket.subscribeTerminal(id: id, subID: subID, sinceSeq: since)
            if sendSize, let size {
                try await socket.requestSize(subID: subID, cols: UInt16(clamping: size.cols), rows: UInt16(clamping: size.rows))
            }
            for item in pending {
                try await socket.sendTerminalInput(subID: subID, clientSeq: item.clientSeq, bytes: item.bytes)
            }
            if focus { try await socket.focusTerminal(id: id) }
        }
        // Then input that was waiting for room, under the same window.
        pumpInput(id)
    }

    /// Runs socket commands one after another in call order.
    private func enqueue(_ command: @escaping (KoreTerminalSocket) async throws -> Void) {
        guard let socket else { return }
        let generation = connectionGeneration
        let previous = commandTail
        commandTail = Task { [weak self] in
            await previous?.value
            guard let self, generation == self.connectionGeneration else { return }
            do {
                try await command(socket)
            } catch {
                guard generation == self.connectionGeneration else { return }
                self.handleDisconnect(message: error.localizedDescription)
            }
        }
    }

    private func handleText(_ text: String) {
        guard let object = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any],
              let type = object["t"] as? String else { return }
        switch type {
        case "event":
            guard let event = KoreControlEvent(json: object) else { return }
            switch control.receive(event) {
            case .apply:
                applyControlEvents([event])
            case .deferred, .stale:
                break
            case let .gap(expected, got):
                // The gapless contract broke: reconnect without `last_seq`,
                // so the daemon restarts the stream and we bootstrap again.
                lastControlError = "event gap: expected seq \(expected), got \(got)"
                handleDisconnect(message: "event gap")
            }
        case "response":
            guard let response = KoreControlResponse(json: object) else { return }
            if let continuation = pendingControlCalls.removeValue(forKey: response.id) {
                if let error = response.error {
                    continuation.resume(throwing: error)
                } else {
                    continuation.resume(returning: response)
                }
                return
            }
            guard let outcome = control.receive(response) else { return }
            switch outcome {
            case let .bootstrapped(released):
                applyControlEvents(released)
            case let .bootstrapFailed(error, released):
                // Terminals keep working without the event stream.
                lastControlError = "\(KoreControlState.bootstrapMethod): \(error.code): \(error.message)"
                applyControlEvents(released)
            }
            if sessions != control.sessions { sessions = control.sessions }
            refreshLayout()
        case "term_input_ack":
            guard let id = object["id"] as? String, var pane = panes[id],
                  let seq = (object["client_seq"] as? NSNumber)?.uint64Value,
                  !ignoredInputAcks.contains(seq) else { return }
            var retry = false
            if object["ok"] as? Bool ?? true {
                _ = pane.input.acknowledge(seq)
            } else {
                let message = object["error"] as? String ?? "input rejected"
                switch pane.input.reject(seq, error: message) {
                case .retryLater:
                    retry = true
                case .unknownSequence:
                    break
                case .rejected, .accepted:
                    pane.lastError = message
                }
            }
            panes[id] = pane
            if retry {
                // Sent again on the retry timer (PROTOCOL_V2.md §2.1.1).
                scheduleInputRetry(id)
            } else if pane.input.retrying.isEmpty {
                // Every item answered `in_flight` has its final answer: the
                // next one starts the backoff over.
                cancelInputRetry(id)
            }
            pumpInput(id)
        case "geom":
            guard let id = object["id"] as? String,
                  let cols = (object["cols"] as? NSNumber)?.intValue,
                  let rows = (object["rows"] as? NSNumber)?.intValue else { return }
            panes[id]?.viewport.cols = cols
            panes[id]?.viewport.rows = rows
            resize(id, cols: cols, rows: rows)
        case "err":
            let message = object["error"] as? String ?? "server error"
            if let id = object["id"] as? String, panes[id] != nil {
                panes[id]?.lastError = message
                if historyLoading.remove(id) != nil { panes[id]?.scrollback.cancelLoadPage() }
            } else {
                // Not about a pane (a refused control message, say): the
                // connection stays usable, so the controller stays open.
                lastControlError = message
            }
        case "pong":
            recordPong()
        default:
            break
        }
    }

    private func handleBinary(_ raw: Data) {
        guard let frame = try? BinaryFrame.decode(raw) else { return }
        if frame.type == .pingPong {
            if frame.subID == 0 { recordPong() }
            return
        }
        guard let id = blockForSubID[frame.subID], let stream = streams[id] else { return }
        let colsBefore = stream.render?.cols
        let update = stream.receive(frame)
        onUpdate?(id, frame, update)
        switch update {
        case let .snapshot(snapshot):
            // Taken after any width change before it in the stream, so
            // history lines up with it: no reflow resubscribe is needed.
            reflowTasks.removeValue(forKey: id)?.cancel()
            // Pages of the same scrollback epoch stay valid; any other
            // snapshot starts history over.
            let kept = panes[id]?.scrollback.observeSnapshot(
                epoch: snapshot.scrollbackEpoch, baseLine: Int(clamping: snapshot.scrollbackBaseLine ?? 0),
                totalLines: Int(clamping: snapshot.scrollbackLines)) ?? false
            if !kept { historyLoading.remove(id) }
            if kept, let render = stream.render, let scrollback = panes[id]?.scrollback {
                render.updateServerHistory(scrollback.linesByIndex, baseLine: scrollback.baseLine, epoch: scrollback.epoch)
            }
            screens[id]?.selection = nil
            if stream.render != nil {
                panes[id]?.viewport.cols = Int(snapshot.size.cols)
                panes[id]?.viewport.rows = Int(snapshot.size.rows)
                panes[id]?.viewport.cursorStyle = snapshot.cursor.style
            } else {
                var viewport = KoreTerminalViewport()
                viewport.cols = Int(snapshot.size.cols)
                viewport.rows = Int(snapshot.size.rows)
                viewport.cursorX = Int(snapshot.cursor.x)
                viewport.cursorY = Int(snapshot.cursor.y)
                viewport.cursorVisible = snapshot.cursor.visible
                viewport.cursorStyle = snapshot.cursor.style
                viewport.modeBits = snapshot.modeBits
                viewport.title = snapshot.title
                viewport.cwd = snapshot.cwd
                viewport.ansi = snapshot.viewportANSI
                panes[id]?.viewport = viewport
            }
        case let .data(payload):
            if stream.render == nil, let text = String(data: payload, encoding: .utf8) {
                panes[id]?.viewport.ansi += text
            }
        case let .resumed(ack):
            if let cols = ack?.cols, let rows = ack?.rows {
                panes[id]?.viewport.cols = cols
                panes[id]?.viewport.rows = rows
            }
            if let pending = stream.sync.pendingResumeSeq { watchResumeDelta(id, seq: pending) }
        case let .resized(cols, rows):
            panes[id]?.viewport.cols = cols
            panes[id]?.viewport.rows = rows
        case .gap, .woken:
            // With epochs the snapshot that follows decides whether loaded
            // pages are still valid; without them they never are.
            if panes[id]?.scrollback.epoch == nil { resetHistory(id) }
            screens[id]?.selection = nil
            panes[id]?.viewport.ansi.removeAll()
            panes[id]?.programStatus.clear()
            panes[id]?.progress.clear()
            panes[id]?.lastSemanticPrompt = nil
            panes[id]?.notifications.removeAll()
        case let .event(event):
            switch event {
            case let .metadata(metadata):
                applyMetadata(metadata, to: id)
            case let .lifecycle(type, _, _):
                if type == "child_exited" {
                    panes[id]?.programStatus.clear()
                    panes[id]?.progress.clear()
                    panes[id]?.lastSemanticPrompt = nil
                }
            }
        case let .unhandled(frame):
            guard frame.type == .termScrollback,
                  let chunk = try? JSONDecoder().decode(KoreScrollbackChunk.self, from: frame.payload) else { return }
            historyLoading.remove(id)
            panes[id]?.scrollback.merge(chunk)
            // A late page of an older epoch was dropped by merge.
            if let render = stream.render, let scrollback = panes[id]?.scrollback,
               chunk.epoch == nil || chunk.epoch == scrollback.epoch,
               render.updateServerHistory(scrollback.linesByIndex, baseLine: scrollback.baseLine,
                                          epoch: scrollback.epoch, totalLines: scrollback.totalLines) {
                // The daemon renumbered its history (reflow, CSI 3 J, reset).
                scheduleReflowResync(id)
            }
        case .duplicateData, .held, .ignoredResume, .redundantGap, .lost, .malformed:
            break
        }
        // A snapshot brings its own coordinates (handled above); any other
        // width change means the daemon reflowed its history.
        if case .snapshot = update {} else if let before = colsBefore, let after = stream.render?.cols, before != after {
            historyReflowed(id)
        }
        if stream.needsResync, subscribed.contains(id) {
            subscribe(id, resync: true)
        }
        if stream.needsPublish { coalescer.markDirty(id) }
    }

    /// A resume ack promised a delta; if it never comes, held output stays
    /// invisible. Resync the pane once the delta is overdue.
    private func watchResumeDelta(_ id: String, seq: UInt64) {
        resumeDeltaTasks[id]?.cancel()
        let generation = connectionGeneration
        let timeout = resumeDeltaTimeout
        resumeDeltaTasks[id] = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(max(0, timeout) * 1_000_000_000))
            guard !Task.isCancelled, let self, self.connectionGeneration == generation,
                  let stream = self.streams[id], stream.abandonResumeDelta(seq: seq),
                  self.subscribed.contains(id) else { return }
            self.subscribe(id, resync: true)
        }
    }

    private func resize(_ id: String, cols: Int, rows: Int) {
        guard let stream = streams[id] else { return }
        let before = stream.render?.cols
        stream.resize(cols: cols, rows: rows)
        if let before, before != stream.render?.cols { historyReflowed(id) }
        if stream.needsPublish { coalescer.markDirty(id) }
    }

    private func resetHistory(_ id: String) {
        historyLoading.remove(id)
        panes[id]?.scrollback.reset()
    }

    /// The daemon reflowed its history at a new width (a newer epoch, with
    /// epochs). History is dropped, pages of older epochs are refused, and
    /// the pane resubscribes for a snapshot once the width settles.
    private func historyReflowed(_ id: String) {
        historyLoading.remove(id)
        if panes[id]?.scrollback.snapshotEpoch != nil {
            panes[id]?.scrollback.expectNewerEpoch()
        } else {
            panes[id]?.scrollback.reset()
        }
        scheduleReflowResync(id)
    }

    /// Resubscribes `id` with `since_seq = 0` once no width change came for
    /// `reflowResyncDelay`. The snapshot has no scrollback, so the engine
    /// holds only the screen and the daemon's history lines up with it
    /// exactly. The size is requested again only when the PTY already has
    /// the size this view wants; a size set by another client is left
    /// alone, so two windows never fight over it.
    private func scheduleReflowResync(_ id: String) {
        guard streams[id]?.render != nil else { return }
        reflowTasks[id]?.cancel()
        let generation = connectionGeneration
        let delay = reflowResyncDelay
        reflowTasks[id] = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(max(0, delay) * 1_000_000_000))
            guard !Task.isCancelled, let self, self.connectionGeneration == generation,
                  self.subscribed.contains(id), let render = self.streams[id]?.render else { return }
            self.reflowTasks[id] = nil
            let ownsSize = self.desiredSizes[id].map { $0.cols == render.cols && $0.rows == render.rows } ?? false
            self.subscribe(id, resync: true, sendSize: ownsSize)
        }
    }

    private func applyMetadata(_ event: KoreTerminalMetadataEvent, to id: String) {
        switch event {
        case let .programStatus(record):
            panes[id]?.programStatus.apply(record)
        case let .semanticPrompt(prompt):
            panes[id]?.lastSemanticPrompt = prompt
            if prompt.kind == .promptStart { panes[id]?.programStatus.clearWorkingOnPrompt() }
        case let .notification(notification):
            panes[id]?.notifications.append(KoreTerminalNotification(source: notification.source,
                                                                     title: notification.title,
                                                                     body: notification.body))
            if let count = panes[id]?.notifications.count, count > 32 {
                panes[id]?.notifications.removeFirst(count - 32)
            }
        case let .progress(progress):
            panes[id]?.progress.apply(progress)
        }
    }

    /// Callers only report failures of the current connection (they check
    /// the generation), so each failure schedules exactly one reconnect,
    /// including a drop before the bound hello.
    private func handleDisconnect(message: String) {
        guard !intentionalClose else { return }
        connectionGeneration &+= 1
        tearDownConnection()
        state = .reconnecting
        scheduleReconnect()
    }

    /// Forgets the current connection. Pane positions are kept for resume.
    private func tearDownConnection() {
        readerTask?.cancel()
        readerTask = nil
        reflowTasks.values.forEach { $0.cancel() }
        reflowTasks.removeAll()
        pingTask?.cancel()
        pingTask = nil
        layoutRefreshTask?.cancel()
        layoutRefreshTask = nil
        reconnectTask?.cancel()
        reconnectTask = nil
        commandTail = nil
        if let socket {
            Task { await socket.closeConnection() }
        }
        socket = nil
        isBound = false
        let dropped = pendingControlCalls
        pendingControlCalls.removeAll()
        for continuation in dropped.values {
            continuation.resume(throwing: KoreWebSocketError.closed)
        }
        lastPingSentAt = nil
        subscribed.removeAll()
        for id in historyLoading { panes[id]?.scrollback.cancelLoadPage() }
        historyLoading.removeAll()
        for id in trackedOrder where panes[id]?.started == true {
            panes[id]?.started = false
        }
    }

    private func scheduleReconnect() {
        guard !intentionalClose else { return }
        let delay = reconnectDelay(attempt)
        attempt += 1
        reconnectTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(max(0, delay) * 1_000_000_000))
            guard !Task.isCancelled else { return }
            await self?.openSocket()
        }
    }

    private func startHeartbeat() {
        pingTask?.cancel()
        let interval = heartbeatInterval
        ping()
        pingTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: UInt64(interval * 1_000_000_000))
                guard !Task.isCancelled else { return }
                self?.ping()
            }
        }
    }

    private func ping() {
        guard isBound else { return }
        lastPingSentAt = Date()
        enqueue { try await $0.sendPing() }
    }

    private func recordPong() {
        guard let sent = lastPingSentAt else { return }
        lastRTTms = Int(Date().timeIntervalSince(sent) * 1000)
        lastPingSentAt = nil
    }

    /// Republishes the session list and refreshes the layout tree when an
    /// event can have changed it.
    private func applyControlEvents(_ events: [KoreControlEvent]) {
        if sessions != control.sessions { sessions = control.sessions }
        if events.contains(where: \.affectsLayout) { refreshLayout() }
        onControlEvents?(events)
    }

    /// Reads the layout tree with `layoutFetcher`; one read at a time, and
    /// one more after it when asked again meanwhile. A failed read keeps
    /// the tree the controller has.
    private func refreshLayout() {
        guard let fetch = layoutFetcher, !intentionalClose else { return }
        guard layoutFetchTask == nil else { layoutFetchAgain = true; return }
        layoutFetchTask = Task { [weak self] in
            let tree = try? await fetch()
            guard !Task.isCancelled, let self else { return }
            self.layoutFetchTask = nil
            if let tree { self.applyLayoutTree(tree) }
            if self.layoutFetchAgain {
                self.layoutFetchAgain = false
                self.refreshLayout()
            }
        }
    }

    private func applyLayoutTree(_ tree: KoreLayoutTree) {
        guard tree.revision >= lastLayoutRevision else { return }
        lastLayoutRevision = tree.revision
        // Publish only a change: every publish re-synchronizes tracking.
        if tree != layoutTree { layoutTree = tree }
    }

    /// Reads the layout tree again now and then: M2 sends no layout events,
    /// so this is how changes made elsewhere arrive.
    private func scheduleLayoutRefresh() {
        layoutRefreshTask?.cancel()
        guard layoutFetcher != nil else { return }
        let interval = layoutRefreshInterval
        layoutRefreshTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: UInt64(interval * 1_000_000_000))
                guard !Task.isCancelled, let self, self.isBound else { return }
                self.refreshLayout()
            }
        }
    }

    private func allocateSubID() -> UInt16 {
        let used = Set(subIDs.values)
        for _ in 0..<65534 {
            let candidate = nextSubID
            nextSubID = nextSubID == 65534 ? 1 : nextSubID + 1
            if !used.contains(candidate) { return candidate }
        }
        return 0
    }

    // MARK: - Test hooks

    /// Drops the connection as a network failure would: the controller
    /// reconnects and resumes on its own.
    func dropConnectionForTesting() {
        guard let socket else { return }
        Task { await socket.closeConnection() }
    }
}
