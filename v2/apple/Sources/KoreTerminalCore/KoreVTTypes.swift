import Foundation

/// Coordinate systems for addressing cells, mirroring `GhosttyPointTag`.
public enum KoreVTCoordinateSpace: Sendable {
    /// The visible screen (row 0 is the top row of the viewport).
    case viewport
    /// Scrollback plus screen (row 0 is the oldest scrollback row).
    case screen
    /// Scrollback only (row 0 is the oldest scrollback row).
    case history
}

public struct KoreVTPoint: Equatable, Sendable {
    public var row: Int
    public var col: Int

    public init(row: Int, col: Int) {
        self.row = row
        self.col = col
    }
}
