import Foundation
import KoreProtocol

/// Routes one terminal subscription's binary frames into its stream position
/// (`KoreTerminalSyncState`) and, when there is one, its VT engine
/// (`KoreTerminalPaneRenderState`).
///
/// Rules:
/// - `TERM_VIEWPORT` re-seeds the engine.
/// - `TERM_DATA` bytes are applied exactly once and in order. A frame's
///   payload covers `seq - length ..< seq`; bytes already applied are
///   trimmed, and a frame that starts past the watermark is missing bytes.
/// - Frames that arrive early (before the snapshot, or before the resume
///   ack or delta of a subscribe, which the daemon may queue behind live
///   output on another priority tier) are held, bounded, and applied once
///   they become contiguous. Call `beginAttach()` when sending a subscribe.
/// - A gap that cannot be filled sets `needsResync`: the owner must
///   subscribe again with `since_seq = 0` to get a fresh snapshot.
/// - `TERM_RESUME_ACK` only moves the watermark once its delta is applied,
///   and is ignored while no snapshot exists.
/// - `seq_gap` and `session_woken` discard the screen until a snapshot;
///   after `session_woken` the daemon sends none on its own, so it also
///   sets `needsResync`.
///
/// Not thread-safe; use it on one thread, like the engine.
public final class KoreTerminalPaneStream {
    public enum Update: Equatable {
        /// A snapshot was applied.
        case snapshot(ViewportSnapshot)
        /// Output applied to the engine (the bytes actually applied).
        case data(Data)
        /// Output already applied; dropped.
        case duplicateData(seq: UInt64)
        /// Output kept until earlier bytes arrive.
        case held(seq: UInt64)
        case resumed(KoreResumeAck?)
        /// A resume ack that arrived while no snapshot exists; ignored.
        case ignoredResume
        case resized(cols: Int, rows: Int)
        /// `seq_gap`: the screen was discarded and a snapshot follows.
        case gap
        /// `seq_gap` repeating the one the last snapshot answered.
        case redundantGap
        /// `session_woken`: the stream restarted at 0; resubscribe.
        case woken
        /// Bytes are missing and cannot arrive by themselves; resubscribe.
        case lost(seq: UInt64)
        /// Any other terminal event (lifecycle or metadata).
        case event(KoreTerminalEvent)
        /// A frame this type does not interpret (scrollback, ping, ...).
        case unhandled(BinaryFrame)
        /// A terminal frame whose payload did not decode.
        case malformed(FrameType)
    }

    /// Frames held at most, and bytes held at most, before giving up and
    /// resynchronizing.
    public static let maxHeldFrames = 1_024
    public static let maxHeldBytes = 8 * 1024 * 1024

    public private(set) var sync = KoreTerminalSyncState()
    public let render: KoreTerminalPaneRenderState?
    /// `TERM_DATA` frames dropped as already applied.
    public private(set) var duplicateFrames = 0
    /// Bytes trimmed from frames that overlapped applied output.
    public private(set) var trimmedBytes = 0
    /// True when the owner must subscribe again with `since_seq = 0`.
    /// Cleared by `beginResync()`.
    public private(set) var needsResync = false

    private var held: [UInt64: Data] = [:]
    private var heldBytes = 0
    /// Highest seq dropped by a hold overflow while waiting for a snapshot.
    /// A snapshot older than it leaves a hole, so the pane must resync.
    private var droppedWhileAwaiting: UInt64 = 0
    /// A subscribe was sent and neither its resume ack nor its snapshot
    /// arrived yet.
    public private(set) var isAttaching = false

    public init(render: KoreTerminalPaneRenderState?) {
        self.render = render
    }

    /// `since_seq` for the next subscribe or resume; 0 asks for a snapshot.
    public var resumeSinceSeq: UInt64 { sync.resumeSinceSeq }
    public var needsFullSnapshot: Bool { sync.needsFullSnapshot }
    public var heldFrameCount: Int { held.count }

    /// True when the engine changed since its last `publish()`.
    public var needsPublish: Bool { render?.hasPendingChanges ?? false }

    @discardableResult
    public func receive(_ frame: BinaryFrame) -> Update {
        switch frame.type {
        case .termViewport:
            guard let snapshot = try? ViewportSnapshot.decode(frame.payload) else { return .malformed(frame.type) }
            sync.observeViewport(seq: frame.seq)
            render?.apply(snapshot)
            needsResync = droppedWhileAwaiting > frame.seq
            droppedWhileAwaiting = 0
            isAttaching = false
            drainHeld()
            return .snapshot(snapshot)
        case .termData:
            return receiveData(seq: frame.seq, payload: frame.payload)
        case .termResumeAck:
            let ack = try? JSONDecoder().decode(KoreResumeAck.self, from: frame.payload)
            guard sync.observeResumeAck(seq: frame.seq, deltaBytes: ack?.deltaBytes) else { return .ignoredResume }
            isAttaching = false
            if let cols = ack?.cols, let rows = ack?.rows {
                resize(cols: cols, rows: rows)
            }
            drainHeld()
            return .resumed(ack)
        case .termResize:
            guard let size = try? JSONDecoder().decode(PaneSize.self, from: frame.payload) else { return .malformed(frame.type) }
            resize(cols: Int(size.cols), rows: Int(size.rows))
            return .resized(cols: Int(size.cols), rows: Int(size.rows))
        case .termEvent:
            guard let event = try? KoreTerminalEvent(decoding: frame.payload) else { return .malformed(frame.type) }
            if case let .lifecycle(type, _, _) = event {
                switch type {
                case "seq_gap":
                    guard sync.observeGap(seq: frame.seq) else { return .redundantGap }
                    discardScreen()
                    return .gap
                case "session_woken":
                    sync.observeWoken()
                    discardScreen()
                    needsResync = true
                    return .woken
                default:
                    break
                }
            }
            return .event(event)
        default:
            return .unhandled(frame)
        }
    }

    /// Follows the daemon's PTY size (`TERM_RESIZE`, `geom`, resume ack).
    public func resize(cols: Int, rows: Int) {
        guard let render, cols > 0, rows > 0, cols != render.cols || rows != render.rows else { return }
        render.resize(cols: cols, rows: rows)
    }

    /// The resume delta for `seq` did not arrive in time (for example the
    /// daemon evicted it). Held output can never become contiguous, so the
    /// pane must resync. Returns true when that changed anything.
    @discardableResult
    public func abandonResumeDelta(seq: UInt64) -> Bool {
        guard sync.pendingResumeSeq == seq else { return false }
        clearHeld()
        needsResync = true
        return true
    }

    /// Call when sending a subscribe: output that skips ahead is held until
    /// its resume ack or snapshot arrives.
    public func beginAttach() {
        isAttaching = true
    }

    /// Call when sending the `since_seq = 0` subscribe that `needsResync`
    /// asked for: the screen is discarded until its snapshot.
    public func beginResync() {
        needsResync = false
        droppedWhileAwaiting = 0
        sync.requireFullSnapshot()
        discardScreen()
    }

    /// The daemon restarted or the identity changed: positions from the old
    /// stream are meaningless, so start over from a full snapshot.
    public func restart() {
        sync = KoreTerminalSyncState()
        needsResync = false
        droppedWhileAwaiting = 0
        isAttaching = false
        discardScreen()
    }

    // MARK: - Private

    private func receiveData(seq: UInt64, payload: Data) -> Update {
        switch sync.classifyData(seq: seq, length: payload.count) {
        case .duplicate:
            duplicateFrames += 1
            return .duplicateData(seq: seq)
        case .awaitingSnapshot:
            return hold(seq: seq, payload: payload)
        case .gap:
            // The daemon can queue a resume delta behind live output on
            // another priority tier; wait for it before calling it lost.
            if isAttaching || sync.pendingResumeSeq != nil { return hold(seq: seq, payload: payload) }
            needsResync = true
            return .lost(seq: seq)
        case .apply:
            let applied = apply(seq: seq, payload: payload)
            drainHeld()
            return .data(applied)
        }
    }

    private func apply(seq: UInt64, payload: Data) -> Data {
        guard case let .apply(dropPrefix) = sync.observeData(seq: seq, length: payload.count) else { return Data() }
        let bytes = dropPrefix > 0 ? payload.dropFirst(dropPrefix) : payload[...]
        trimmedBytes += dropPrefix
        if !bytes.isEmpty { render?.feed(Data(bytes)) }
        return Data(bytes)
    }

    private func hold(seq: UInt64, payload: Data) -> Update {
        guard seq != 0 else { return .held(seq: seq) }
        if held[seq] == nil {
            held[seq] = payload
            heldBytes += payload.count
        }
        if held.count > Self.maxHeldFrames || heldBytes > Self.maxHeldBytes {
            if sync.needsFullSnapshot {
                droppedWhileAwaiting = max(droppedWhileAwaiting, held.keys.max() ?? 0)
            } else {
                needsResync = true
            }
            clearHeld()
        }
        return .held(seq: seq)
    }

    /// Applies held frames that became contiguous, in stream order.
    private func drainHeld() {
        guard !held.isEmpty, !sync.needsFullSnapshot else { return }
        for seq in held.keys.sorted() {
            guard let payload = held[seq] else { continue }
            switch sync.classifyData(seq: seq, length: payload.count) {
            case .duplicate:
                duplicateFrames += 1
                remove(seq)
            case .apply:
                _ = apply(seq: seq, payload: payload)
                remove(seq)
            case .gap:
                // Still waiting for a resume delta: keep the rest.
                if isAttaching || sync.pendingResumeSeq != nil { return }
                clearHeld()
                needsResync = true
                return
            case .awaitingSnapshot:
                return
            }
        }
    }

    private func remove(_ seq: UInt64) {
        if let payload = held.removeValue(forKey: seq) { heldBytes -= payload.count }
    }

    private func clearHeld() {
        held.removeAll()
        heldBytes = 0
    }

    private func discardScreen() {
        clearHeld()
        render?.resetForGap()
    }
}
