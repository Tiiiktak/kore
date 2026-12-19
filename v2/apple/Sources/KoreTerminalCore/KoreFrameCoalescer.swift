import Foundation

/// Collects "this pane changed" marks between display frames.
///
/// The first mark after a frame calls `requestFrame` once; later marks only
/// join the pending set. The frame callback calls `takeFrame()` to get every
/// pane marked since the previous frame, so a burst of thousands of
/// `TERM_DATA` frames produces one publish per pane per display frame.
///
/// Not thread-safe; use it from one thread (the main thread in the app).
public final class KoreFrameCoalescer<ID: Hashable> {
    private let requestFrame: () -> Void
    public private(set) var pending: Set<ID> = []
    /// True between a `requestFrame` call and the `takeFrame()` that answers it.
    public private(set) var isFrameRequested = false

    public init(requestFrame: @escaping () -> Void) {
        self.requestFrame = requestFrame
    }

    public func markDirty(_ id: ID) {
        pending.insert(id)
        guard !isFrameRequested else { return }
        isFrameRequested = true
        requestFrame()
    }

    /// Forgets a pane, for example after it was closed. A frame already
    /// requested still arrives and may come back empty.
    public func remove(_ id: ID) {
        pending.remove(id)
    }

    /// Forgets every pane and any frame request in flight. Call after the
    /// frame scheduler was invalidated: the request it was answering will
    /// never arrive, so the next mark must request a new frame.
    public func removeAll() {
        pending.removeAll()
        isFrameRequested = false
    }

    /// Call once per display frame. Returns the panes to publish and clears
    /// the pending set; marks made after this call request a new frame.
    public func takeFrame() -> Set<ID> {
        isFrameRequested = false
        let frame = pending
        pending.removeAll(keepingCapacity: true)
        return frame
    }
}
