import Foundation
import KoreProtocol

/// Routes one terminal subscription's binary frames into its stream position
/// (`KoreTerminalSyncState`) and, when there is one, its VT engine
/// (`KoreTerminalPaneRenderState`), in the order the daemon sends them.
///
/// The app's stream model and the live-daemon test both drive panes through
/// this type, so the test exercises the same ordering rules:
/// - `TERM_VIEWPORT` re-seeds the engine.
/// - `TERM_DATA` is applied once: frames whose `seq` is already covered by a
///   snapshot or earlier data are reported as duplicates and not fed.
/// - `TERM_RESUME_ACK` only moves the watermark once its delta is applied.
/// - `seq_gap` resets the engine until the next snapshot.
/// - `TERM_RESIZE` and the ack's size resize the engine.
///
/// Not thread-safe; use it on one thread, like the engine.
public final class KoreTerminalPaneStream {
    public enum Update {
        /// A snapshot was applied.
        case snapshot(ViewportSnapshot)
        /// In-sequence output; already fed to the engine, if any.
        case data(Data)
        /// Output already covered by the watermark; not applied.
        case duplicateData(seq: UInt64)
        case resumed(KoreResumeAck?)
        case resized(cols: Int, rows: Int)
        /// `seq_gap`: the screen was discarded and a snapshot follows.
        case gap
        /// `seq_gap` already covered by the last snapshot; nothing changed.
        case redundantGap
        /// Any other terminal event (lifecycle or metadata).
        case event(KoreTerminalEvent)
        /// A frame this type does not interpret (scrollback, ping, ...).
        case unhandled(BinaryFrame)
        /// A terminal frame whose payload did not decode.
        case malformed(FrameType)
    }

    public private(set) var sync = KoreTerminalSyncState()
    public let render: KoreTerminalPaneRenderState?
    /// Count of `TERM_DATA` frames dropped as already applied.
    public private(set) var duplicateFrames = 0

    public init(render: KoreTerminalPaneRenderState?) {
        self.render = render
    }

    /// `since_seq` for the next subscribe or resume.
    public var resumeSinceSeq: UInt64 { sync.resumeSinceSeq }

    /// True when the engine changed since its last `publish()`.
    public var needsPublish: Bool { render?.hasPendingChanges ?? false }

    @discardableResult
    public func receive(_ frame: BinaryFrame) -> Update {
        switch frame.type {
        case .termViewport:
            guard let snapshot = try? ViewportSnapshot.decode(frame.payload) else { return .malformed(frame.type) }
            sync.observeViewport(seq: frame.seq)
            render?.apply(snapshot)
            return .snapshot(snapshot)
        case .termData:
            guard sync.observeData(seq: frame.seq) else {
                duplicateFrames += 1
                return .duplicateData(seq: frame.seq)
            }
            render?.feed(frame.payload)
            return .data(frame.payload)
        case .termResumeAck:
            let ack = try? JSONDecoder().decode(KoreResumeAck.self, from: frame.payload)
            sync.observeResumeAck(seq: frame.seq, deltaBytes: ack?.deltaBytes)
            if let cols = ack?.cols, let rows = ack?.rows {
                resize(cols: cols, rows: rows)
            }
            return .resumed(ack)
        case .termResize:
            guard let size = try? JSONDecoder().decode(PaneSize.self, from: frame.payload) else { return .malformed(frame.type) }
            resize(cols: Int(size.cols), rows: Int(size.rows))
            return .resized(cols: Int(size.cols), rows: Int(size.rows))
        case .termEvent:
            guard let event = try? KoreTerminalEvent(decoding: frame.payload) else { return .malformed(frame.type) }
            if case let .lifecycle(type, _, _) = event, type == "seq_gap" {
                guard sync.observeGap(seq: frame.seq) else { return .redundantGap }
                render?.resetForGap()
                return .gap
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

    /// The daemon restarted or the identity changed: positions from the old
    /// stream are meaningless, so start over from a full snapshot.
    public func restart() {
        sync = KoreTerminalSyncState()
        render?.resetForGap()
        render?.updateServerHistory([:])
    }
}
