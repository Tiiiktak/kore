import Foundation

/// The client's `hello.client.instance_id`: with the principal, the key of
/// the daemon's input dedup cache (`(InputDedupKey, block_id)`).
///
/// One identity must keep one `client_seq` counter per block for as long as
/// it is used, or the daemon takes new input for a duplicate of old input.
/// `process(kind:)` gives one identity per process, paired with
/// `KoreClientSeqLedger.process`.
public struct KoreClientIdentity: Codable, Equatable, Sendable {
    public let clientID: String

    public init(clientID: String) {
        self.clientID = clientID
    }

    public static func generate(kind: String) -> KoreClientIdentity {
        let prefix: String
        switch kind {
        case "macos": prefix = "mac"
        case "ios": prefix = "ios"
        case "web": prefix = "web"
        default: prefix = "cli"
        }
        let raw = UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
        return KoreClientIdentity(clientID: "\(prefix)-\(raw.prefix(12))")
    }

    private static let processLock = NSLock()
    nonisolated(unsafe) private static var processIdentities: [String: KoreClientIdentity] = [:]

    /// One identity per `kind` for the life of the process, so every
    /// connection of this app instance shares one dedup key.
    public static func process(kind: String) -> KoreClientIdentity {
        processLock.lock(); defer { processLock.unlock() }
        if let identity = processIdentities[kind] { return identity }
        let identity = generate(kind: kind)
        processIdentities[kind] = identity
        return identity
    }

    public static func loadOrCreate(kind: String, defaults: UserDefaults = .standard, key: String = "kore.clientIdentity.v2") -> KoreClientIdentity {
        if let data = defaults.data(forKey: key),
           let stored = try? JSONDecoder().decode(KoreClientIdentity.self, from: data),
           isValidClientID(stored.clientID) {
            return stored
        }
        let identity = generate(kind: kind)
        if let data = try? JSONEncoder().encode(identity) {
            defaults.set(data, forKey: key)
        }
        return identity
    }

    /// Usable as `hello.client.instance_id` (at most 64 bytes).
    public static func isValidClientID(_ value: String) -> Bool {
        let permitted = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._:-")
        return !value.isEmpty && value.utf8.count <= KoreControl.instanceIDMaxBytes
            && value.unicodeScalars.allSatisfy(permitted.contains)
    }
}

/// The next `client_seq` per `(instance_id, block_id)`. Values only grow,
/// so a pane rebuilt under the same identity never reuses a sequence the
/// daemon's dedup window still holds.
public final class KoreClientSeqLedger: @unchecked Sendable {
    private let lock = NSLock()
    private var next: [String: UInt64] = [:]

    public init() {}

    /// Shared by every controller of this process; use it with
    /// `KoreClientIdentity.process(kind:)`.
    public static let process = KoreClientSeqLedger()

    private static func key(_ instanceID: String, _ blockID: String) -> String { "\(instanceID)\u{0}\(blockID)" }

    /// The next unused `client_seq`, 1 for a block never seen.
    public func nextClientSeq(instanceID: String, blockID: String) -> UInt64 {
        lock.lock(); defer { lock.unlock() }
        return next[Self.key(instanceID, blockID)] ?? 1
    }

    /// Records that every value below `value` is taken.
    public func reserve(upTo value: UInt64, instanceID: String, blockID: String) {
        lock.lock(); defer { lock.unlock() }
        let key = Self.key(instanceID, blockID)
        next[key] = max(next[key] ?? 1, value)
    }
}

/// One input that has been accepted by the local transport but not yet ACKed
/// by the daemon. The same `clientSeq` must be reused when replaying after a
/// reconnect so the daemon's `(client_id, block_id)` cache suppresses duplicates.
public struct KorePendingInput: Equatable, Sendable {
    public let clientSeq: UInt64
    public let bytes: Data

    public init(clientSeq: UInt64, bytes: Data) {
        self.clientSeq = clientSeq
        self.bytes = bytes
    }
}

public enum KoreInputAckDisposition: Equatable, Sendable {
    case accepted(deduped: Bool)
    case rejected(String)
    /// `in_flight`: the daemon is still writing an earlier copy of this
    /// `client_seq`, or its dedup window is full of writes in flight. The
    /// input stays pending and is sent again later (PROTOCOL_V2.md §2.1.1).
    case retryLater
    case unknownSequence
}

/// One input accepted for sending but not on the wire yet. It is given its
/// `client_seq` only when it is sent, so sequence order is wire order.
public struct KoreQueuedInput: Equatable, Sendable {
    public let bytes: Data
    /// A chunk of a paste or of a large input: sent under the tighter
    /// `KoreInputWindow.maxBulkInFlight` limit.
    public let bulk: Bool

    public init(bytes: Data, bulk: Bool) {
        self.bytes = bytes
        self.bulk = bulk
    }
}

/// How much sequenced input may be sent and not yet acknowledged.
///
/// The daemon keeps at most 256 critical-tier acks in its outbox and 512
/// sequences in its dedup cache per client, and its PTY buffer is 4 MiB,
/// so the defaults stay well inside all three.
public struct KoreInputWindow: Equatable, Sendable {
    /// Items in flight, of any kind.
    public var maxInFlight: Int
    /// Items in flight before another bulk item (a paste chunk) is sent.
    public var maxBulkInFlight: Int
    /// Unacknowledged bytes. A single item is always sent when nothing is
    /// in flight, whatever its size.
    public var maxInFlightBytes: Int

    public init(maxInFlight: Int, maxBulkInFlight: Int, maxInFlightBytes: Int) {
        self.maxInFlight = maxInFlight
        self.maxBulkInFlight = maxBulkInFlight
        self.maxInFlightBytes = maxInFlightBytes
    }

    public static let standard = KoreInputWindow(maxInFlight: 256, maxBulkInFlight: 64, maxInFlightBytes: 1024 * 1024)
}

/// Per-subscription input sequence allocator, send queue and retry queue.
///
/// Input waits in `outgoing` (first in, first out) until the window allows
/// it on the wire; `takeSendable` then gives it the next `client_seq` and
/// moves it to `pending`. `pending` is cleared only by the matching ACK and
/// is replayed after a reconnect. Both are discarded when the daemon
/// `bootID` changes, because the daemon's in-memory dedup cache is lost
/// across a restart and stale commands must not be replayed blindly.
public struct KoreInputTrackingState: Equatable, Sendable {
    public private(set) var nextClientSeq: UInt64 = 1
    /// Sent and not yet acknowledged ("in flight").
    public private(set) var pending: [KorePendingInput] = []
    /// Accepted and not yet sent, oldest first.
    public private(set) var outgoing: [KoreQueuedInput] = []

    /// `nextClientSeq` continues a counter kept elsewhere, so a rebuilt pane
    /// never reuses a `client_seq` the daemon's dedup cache still holds for
    /// the same client identity.
    public init(nextClientSeq: UInt64 = 1) {
        self.nextClientSeq = max(1, nextClientSeq)
    }

    /// Bytes sent and not yet acknowledged.
    public var inFlightBytes: Int { pending.reduce(0) { $0 + $1.bytes.count } }

    /// Bytes waiting in `outgoing`.
    public var queuedBytes: Int { outgoing.reduce(0) { $0 + $1.bytes.count } }

    /// Items in flight plus items waiting to be sent.
    public var backlog: Int { pending.count + outgoing.count }

    /// Allocate the next sequence and add the payload to `pending` at once,
    /// bypassing `outgoing` and the window. `clientSeq == 0` is reserved for
    /// fire-and-forget writes and therefore returns nil.
    public mutating func enqueue(_ bytes: Data, sequenced: Bool = true) -> KorePendingInput? {
        guard sequenced else { return nil }
        let item = KorePendingInput(clientSeq: allocateClientSeq(), bytes: bytes)
        pending.append(item)
        return item
    }

    /// Adds a payload to the end of `outgoing`. It is sent, in order, by a
    /// later `takeSendable`.
    public mutating func queue(_ bytes: Data, bulk: Bool = false) {
        outgoing.append(KoreQueuedInput(bytes: bytes, bulk: bulk))
    }

    /// Moves items from the front of `outgoing` to `pending`, with
    /// consecutive sequences, while `window` allows, and returns them for
    /// sending. The front item blocks everything behind it, so input
    /// reaches the program in the order it was queued.
    public mutating func takeSendable(window: KoreInputWindow = .standard) -> [KorePendingInput] {
        var sent: [KorePendingInput] = []
        var bytes = inFlightBytes
        var taken = 0
        for head in outgoing {
            let limit = head.bulk ? min(window.maxBulkInFlight, window.maxInFlight) : window.maxInFlight
            guard pending.count < limit,
                  pending.isEmpty || bytes + head.bytes.count <= window.maxInFlightBytes else { break }
            let item = KorePendingInput(clientSeq: allocateClientSeq(), bytes: head.bytes)
            pending.append(item)
            sent.append(item)
            bytes += head.bytes.count
            taken += 1
        }
        outgoing.removeFirst(taken)
        return sent
    }

    private mutating func allocateClientSeq() -> UInt64 {
        let seq = nextClientSeq
        nextClientSeq = nextClientSeq == UInt64.max ? 1 : nextClientSeq + 1
        return seq
    }

    /// Splits `data` into pieces of at most `maxBytes`, never inside a UTF-8
    /// sequence: each cut backs up to a byte that is not a continuation byte
    /// (`10xxxxxx`). A run of continuation bytes longer than `maxBytes`
    /// (not valid UTF-8) is cut at `maxBytes`. Empty input gives no pieces.
    public static func splitUTF8(_ data: Data, maxBytes: Int) -> [Data] {
        precondition(maxBytes > 0)
        var pieces: [Data] = []
        var start = data.startIndex
        while start < data.endIndex {
            var end = data.index(start, offsetBy: maxBytes, limitedBy: data.endIndex) ?? data.endIndex
            if end < data.endIndex {
                var cut = end
                while cut > start, data[cut] & 0xC0 == 0x80 { cut -= 1 }
                if cut > start { end = cut }
            }
            pieces.append(Data(data[start..<end]))
            start = end
        }
        return pieces
    }

    public mutating func acknowledge(_ clientSeq: UInt64) -> KoreInputAckDisposition {
        guard clientSeq != 0 else { return .accepted(deduped: false) }
        guard let index = pending.firstIndex(where: { $0.clientSeq == clientSeq }) else {
            return .unknownSequence
        }
        pending.remove(at: index)
        awaitingRetry.removeAll { $0 == clientSeq }
        retrying.remove(clientSeq)
        return .accepted(deduped: false)
    }

    /// The daemon's answer for a duplicate whose original is still being
    /// written, or for a window full of writes in flight.
    public static let inFlightError = "in_flight"

    /// Items the daemon answered `in_flight`, to send again with the same
    /// `client_seq`, oldest first.
    public private(set) var awaitingRetry: [UInt64] = []

    /// Every `client_seq` answered `in_flight` that has no final answer yet
    /// (an ack, or another error), whether or not it was sent again since.
    /// The retry backoff starts over only once this is empty.
    public private(set) var retrying: Set<UInt64> = []

    public mutating func reject(_ clientSeq: UInt64, error: String) -> KoreInputAckDisposition {
        guard clientSeq != 0 else { return .rejected(error) }
        if error == Self.inFlightError {
            // A late answer for input that already has its final one: nothing
            // to do, and nothing to show.
            guard pending.contains(where: { $0.clientSeq == clientSeq }) else { return .unknownSequence }
            // Never drop it: the original may still fail and roll back.
            if !awaitingRetry.contains(clientSeq) { awaitingRetry.append(clientSeq) }
            retrying.insert(clientSeq)
            return .retryLater
        }
        pending.removeAll { $0.clientSeq == clientSeq }
        awaitingRetry.removeAll { $0 == clientSeq }
        retrying.remove(clientSeq)
        return .rejected(error)
    }

    /// Takes the items waiting to be sent again, in `client_seq` order.
    /// They stay in `retrying` until they get a final answer.
    public mutating func takeRetries() -> [KorePendingInput] {
        let seqs = Set(awaitingRetry)
        awaitingRetry.removeAll()
        return pending.filter { seqs.contains($0.clientSeq) }
    }

    /// Forgets the retry state, when every pending item is about to be sent
    /// again anyway (a new subscription replays them all).
    public mutating func clearRetries() {
        awaitingRetry.removeAll()
        retrying.removeAll()
    }

    /// Returns the oldest pending item matching `clientSeq` for replay.
    public func replayableInput(clientSeq: UInt64) -> KorePendingInput? {
        pending.first { $0.clientSeq == clientSeq }
    }

    /// Drop all input, in flight and not yet sent, after an observed daemon
    /// restart or identity change.
    public mutating func discardPending(reason _: String = "identity_or_boot_changed") {
        pending.removeAll()
        outgoing.removeAll()
        clearRetries()
    }
}

/// JSON payload of `TERM_RESUME_ACK`. The resume watermark itself is the
/// frame header's `seq`.
public struct KoreResumeAck: Decodable, Equatable, Sendable {
    public var resumed: Bool
    public var cols: Int?
    public var rows: Int?
    /// Length of the delta `TERM_DATA` that follows; nil from daemons that
    /// predate the field.
    public var deltaBytes: Int?

    enum CodingKeys: String, CodingKey {
        case resumed, cols, rows, deltaBytes = "delta_bytes"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        resumed = try c.decodeIfPresent(Bool.self, forKey: .resumed) ?? true
        cols = try c.decodeIfPresent(Int.self, forKey: .cols)
        rows = try c.decodeIfPresent(Int.self, forKey: .rows)
        deltaBytes = try c.decodeIfPresent(Int.self, forKey: .deltaBytes)
    }
}

/// Observed daemon lifecycle and output watermark for a terminal subscription.
public struct KoreTerminalSyncState: Equatable, Sendable {
    public private(set) var bootID: String?
    public private(set) var lastAppliedSeq: UInt64 = 0
    public private(set) var needsFullSnapshot = true
    public private(set) var sawGap = false
    /// Stream position of the last full snapshot applied.
    public private(set) var snapshotSeq: UInt64?
    /// Header `seq` of a `TERM_RESUME_ACK` whose delta `TERM_DATA` has not
    /// been applied yet. `lastAppliedSeq` stays behind it until that frame
    /// arrives, so a reconnect in between resumes from before the delta.
    public private(set) var pendingResumeSeq: UInt64?

    public init() {}

    /// Takes `welcome.boot_id`. Returns `true` when the daemon restarted and
    /// the caller must discard any queued inputs and terminal state
    /// associated with the previous boot.
    @discardableResult
    public mutating func observeBoot(bootID: String?) -> Bool {
        let restarted = bootID != nil && bootID != self.bootID
        if let bootID { self.bootID = bootID }
        if restarted {
            lastAppliedSeq = 0
            snapshotSeq = nil
            needsFullSnapshot = true
            sawGap = false
            pendingResumeSeq = nil
        }
        return restarted
    }

    public mutating func observeViewport(seq: UInt64) {
        lastAppliedSeq = seq
        snapshotSeq = seq
        needsFullSnapshot = false
        sawGap = false
        pendingResumeSeq = nil
    }

    /// What to do with one `TERM_DATA` frame.
    public enum DataDisposition: Equatable, Sendable {
        /// Apply the payload after dropping its first `dropPrefix` bytes,
        /// which overlap output already applied.
        case apply(dropPrefix: Int)
        /// Entirely covered by output already applied.
        case duplicate
        /// Starts after `lastAppliedSeq`: bytes are missing in between.
        case gap
        /// No screen to apply it to until a full snapshot arrives.
        case awaitingSnapshot
    }

    /// Classifies a `TERM_DATA` frame without changing the watermark. Its
    /// header `seq` is the stream offset after the payload, so the payload
    /// starts at `seq - length`. `seq == 0` is untracked and always applied
    /// (once a snapshot exists).
    public func classifyData(seq: UInt64, length: Int) -> DataDisposition {
        guard !needsFullSnapshot else { return .awaitingSnapshot }
        guard seq != 0 else { return .apply(dropPrefix: 0) }
        guard seq > lastAppliedSeq else { return .duplicate }
        let length = UInt64(max(0, length))
        let start = seq >= length ? seq - length : 0
        guard start <= lastAppliedSeq else { return .gap }
        return .apply(dropPrefix: Int(lastAppliedSeq - start))
    }

    /// Classifies a `TERM_DATA` frame and, when it is to be applied, moves
    /// the watermark to its end. The caller must apply exactly the payload
    /// suffix the result names, or nothing for any other result.
    @discardableResult
    public mutating func observeData(seq: UInt64, length: Int) -> DataDisposition {
        let disposition = classifyData(seq: seq, length: length)
        if case .apply = disposition, seq != 0 {
            lastAppliedSeq = seq
            if let pending = pendingResumeSeq, seq >= pending { pendingResumeSeq = nil }
        }
        return disposition
    }

    /// Records a `TERM_RESUME_ACK` (header `seq` = resume watermark).
    ///
    /// With `deltaBytes == 0` nothing follows and the watermark is applied
    /// at once. With `deltaBytes > 0` one `TERM_DATA` frame with the same
    /// `seq` follows, carrying the missed bytes; the watermark only advances
    /// when `observeData` sees it. An ack without `delta_bytes` (older
    /// daemons) is treated as "data may follow".
    ///
    /// Returns `false` and changes nothing while a full snapshot is needed:
    /// a resume continues a screen, and there is none to continue.
    @discardableResult
    public mutating func observeResumeAck(seq: UInt64, deltaBytes: Int?) -> Bool {
        guard !needsFullSnapshot else { return false }
        sawGap = false
        if deltaBytes == 0 {
            if seq > lastAppliedSeq { lastAppliedSeq = seq }
            pendingResumeSeq = nil
        } else if seq > lastAppliedSeq {
            pendingResumeSeq = seq
        } else {
            pendingResumeSeq = nil
        }
        return true
    }

    /// Returns `true` when the caller must discard its screen. Only a repeat
    /// of the gap the last snapshot was taken for (same `seq`) changes
    /// nothing; any other gap, including one at a lower `seq` after the
    /// daemon's stream restarted, needs a fresh snapshot.
    @discardableResult
    public mutating func observeGap(seq: UInt64) -> Bool {
        if !needsFullSnapshot, snapshotSeq == seq {
            return false
        }
        sawGap = true
        requireFullSnapshot()
        return true
    }

    /// `session_woken`: the daemon restarted the block's byte stream at 0,
    /// so earlier positions mean nothing. A full snapshot is needed.
    public mutating func observeWoken() {
        sawGap = true
        requireFullSnapshot()
    }

    /// Drops the position; the next subscribe must ask for a full snapshot.
    public mutating func requireFullSnapshot() {
        needsFullSnapshot = true
        lastAppliedSeq = 0
        snapshotSeq = nil
        pendingResumeSeq = nil
    }

    /// Resume request watermark. A gap or an unconfirmed daemon boot must force
    /// a full viewport (`since_seq == 0`) rather than an unsafe delta replay.
    public var resumeSinceSeq: UInt64 {
        needsFullSnapshot ? 0 : lastAppliedSeq
    }
}

/// One lazy page of ANSI-formatted scrollback lines returned by
/// `TERM_SCROLLBACK` (0x06) in response to `TERM_SCROLLBACK_REQ` (0x07).
///
/// With monotonic coordinates (PROTOCOL_V2 §2.6) `startLine` is an absolute
/// line index within `epoch`, and the daemon keeps lines
/// `baseLine ..< baseLine + totalLines`. Older daemons send neither field;
/// their line numbers start at 0 in the current ring (`baseLine` 0).
public struct KoreScrollbackChunk: Decodable, Equatable, Sendable {
    public let startLine: Int
    public let totalLines: Int
    public let baseLine: Int
    /// Nil from older daemons (or 0, the daemon's "unknown").
    public let epoch: UInt64?
    public let lines: [String]

    enum CodingKeys: String, CodingKey {
        case startLine = "start_line"
        case totalLines = "total_lines"
        case baseLine = "base_line"
        case epoch
        case lines
    }

    public init(startLine: Int, totalLines: Int, lines: [String], baseLine: Int = 0, epoch: UInt64? = nil) {
        self.startLine = startLine
        self.totalLines = totalLines
        self.baseLine = baseLine
        self.epoch = epoch
        self.lines = lines
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        startLine = try c.decode(Int.self, forKey: .startLine)
        totalLines = try c.decode(Int.self, forKey: .totalLines)
        baseLine = try c.decodeIfPresent(Int.self, forKey: .baseLine) ?? 0
        epoch = try c.decodeIfPresent(UInt64.self, forKey: .epoch).flatMap { $0 == 0 ? nil : $0 }
        lines = try c.decode([String].self, forKey: .lines)
    }

    /// One past the newest line the daemon keeps.
    public var endLine: Int { baseLine + totalLines }
}

/// Client-side paging state for lazily loaded scrollback history.
///
/// Lines are keyed by their absolute index so overlapping pages from retries or
/// reconnects merge idempotently. `oldestLoadedLine` is the next line to request
/// when the user scrolls toward the top of the viewport.
///
/// With monotonic coordinates (`epoch` non-nil) indices stay valid while the
/// daemon trims old lines, so loaded lines are kept across snapshots of the
/// same epoch and dropped when the epoch changes. Without them (older
/// daemons) indices shift on every trim, and the owner must `reset()` on
/// every snapshot, gap or width change.
public struct KoreScrollbackState: Equatable, Sendable {
    public private(set) var linesByIndex: [Int: String] = [:]
    public private(set) var totalLines: Int = 0
    /// Oldest line the daemon still keeps.
    public private(set) var baseLine: Int = 0
    public private(set) var epoch: UInt64?
    /// Epoch of the last snapshot, and width changes (reflows) seen since.
    /// Every reflow moves the daemon to a newer epoch, so pages below
    /// `snapshotEpoch + reflowsSinceSnapshot` are late replies. An epoch
    /// learned from a reply does not move this base: that reply may report
    /// the very reflow whose resize event is still on its way.
    public private(set) var snapshotEpoch: UInt64?
    public private(set) var reflowsSinceSnapshot: UInt64 = 0
    public private(set) var oldestLoadedLine: Int?
    public private(set) var isLoadingPage = false
    public private(set) var hasMore: Bool = true

    public init() {}

    public var orderedLines: [String] {
        linesByIndex.keys.sorted().compactMap { linesByIndex[$0] }
    }

    public var isEmpty: Bool { linesByIndex.isEmpty }

    /// Pages of epochs below this are dropped. Epochs only grow
    /// (PROTOCOL_V2 §2.6).
    public var epochFloor: UInt64 {
        guard let snapshotEpoch else { return 0 }
        return snapshotEpoch + reflowsSinceSnapshot
    }

    /// Takes the coordinates of a new snapshot. Returns true when loaded
    /// lines were kept (same epoch), false when they were dropped.
    @discardableResult
    public mutating func observeSnapshot(epoch: UInt64?, baseLine: Int, totalLines: Int) -> Bool {
        let kept = epoch != nil && epoch == self.epoch
        if !kept { reset() }
        self.epoch = epoch
        // Snapshots arrive in stream order, so theirs is the current epoch.
        snapshotEpoch = epoch
        reflowsSinceSnapshot = 0
        self.baseLine = baseLine
        self.totalLines = totalLines
        // Lines the daemon trimmed since stay loaded; they can only not be
        // requested again.
        hasMore = (oldestLoadedLine ?? (baseLine + totalLines)) > baseLine
        return kept
    }

    /// The daemon reflowed (a width change) into a newer epoch: loaded
    /// lines are dropped, and pages older than that epoch are refused.
    public mutating func expectNewerEpoch() {
        linesByIndex.removeAll()
        totalLines = 0
        baseLine = 0
        epoch = nil
        oldestLoadedLine = nil
        isLoadingPage = false
        hasMore = true
        if snapshotEpoch != nil { reflowsSinceSnapshot += 1 }
    }

    /// Merge one server page. Returns false when the page carried no new
    /// lines. Pages travel on a lower-priority queue than snapshots, so a
    /// page from an older epoch can still arrive after a newer snapshot; it
    /// is dropped. A page from a newer epoch drops every loaded line first.
    @discardableResult
    public mutating func merge(_ chunk: KoreScrollbackChunk) -> Bool {
        if let chunkEpoch = chunk.epoch {
            if chunkEpoch < max(epochFloor, epoch ?? 0) {
                isLoadingPage = false
                return false
            }
            if chunkEpoch != epoch {
                linesByIndex.removeAll()
                totalLines = 0
                baseLine = 0
                oldestLoadedLine = nil
                hasMore = true
                epoch = chunkEpoch
            }
        }
        // The daemon answers with an empty page and total 0 while the
        // alternate screen is active. That says nothing about the primary
        // screen's history, so it must not end paging for good.
        if chunk.totalLines == 0 && chunk.lines.isEmpty {
            isLoadingPage = false
            return false
        }
        baseLine = chunk.baseLine
        totalLines = chunk.epoch == nil ? max(totalLines, chunk.totalLines) : chunk.totalLines
        var inserted = false
        for (offset, line) in chunk.lines.enumerated() {
            let index = chunk.startLine + offset
            guard index >= chunk.baseLine, index < chunk.endLine else { continue }
            if linesByIndex[index] == nil { inserted = true }
            linesByIndex[index] = line
        }
        if let first = linesByIndex.keys.min() {
            oldestLoadedLine = first
        } else if chunk.startLine > baseLine {
            oldestLoadedLine = chunk.startLine
        }
        hasMore = (oldestLoadedLine ?? baseLine) > baseLine
        isLoadingPage = false
        return inserted
    }

    /// Begin loading the next older page. Returns the `before_line` argument
    /// for `TERM_SCROLLBACK_REQ`, or nil when a load is already in flight or
    /// the beginning of history has been reached.
    public mutating func beginLoadPage(count _: Int = 200) -> Int? {
        guard !isLoadingPage, hasMore else { return nil }
        isLoadingPage = true
        return oldestLoadedLine ?? (baseLine + totalLines)
    }

    public mutating func cancelLoadPage() {
        isLoadingPage = false
    }

    public mutating func reset() {
        linesByIndex.removeAll()
        totalLines = 0
        baseLine = 0
        epoch = nil
        snapshotEpoch = nil
        reflowsSinceSnapshot = 0
        oldestLoadedLine = nil
        isLoadingPage = false
        hasMore = true
    }
}
