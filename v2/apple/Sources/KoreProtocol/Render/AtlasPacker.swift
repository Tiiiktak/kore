import Foundation

/// Shelf packer for glyph atlases.
///
/// Terminal glyphs come in very few heights (one font size, a couple of
/// fallback fonts), so shelves waste little space and allocation is O(shelves).
/// Growing the atlas keeps every existing placement valid: shelves only gain
/// room to the right and new shelves open below, so cached glyph coordinates
/// never need to be rewritten.
public struct KoreAtlasPacker: Equatable, Sendable {
    public struct Shelf: Equatable, Sendable {
        public var y: Int
        public var height: Int
        public var nextX: Int
    }

    public private(set) var width: Int
    public private(set) var height: Int
    /// Empty pixels kept between neighbours so filtering never bleeds.
    public let padding: Int
    public private(set) var shelves: [Shelf] = []

    public init(width: Int, height: Int, padding: Int = 1) {
        self.width = width
        self.height = height
        self.padding = padding
    }

    private var nextShelfY: Int {
        shelves.last.map { $0.y + $0.height + padding } ?? padding
    }

    /// Reserves a `width` x `height` rectangle and returns its top-left
    /// corner, or `nil` when the atlas is full.
    public mutating func insert(width w: Int, height h: Int) -> SIMD2<Int>? {
        guard w > 0, h > 0, w + padding * 2 <= width else { return nil }
        // Best fit: the shortest shelf that holds the glyph without wasting
        // more than a third of its height.
        var best: Int?
        for index in shelves.indices {
            let shelf = shelves[index]
            guard shelf.height >= h, shelf.height * 3 <= h * 4 + 3,
                  shelf.nextX + w + padding <= width else { continue }
            if best == nil || shelf.height < shelves[best!].height { best = index }
        }
        if let best {
            let origin = SIMD2(shelves[best].nextX, shelves[best].y)
            shelves[best].nextX += w + padding
            return origin
        }
        let y = nextShelfY
        guard y + h + padding <= height else { return nil }
        shelves.append(Shelf(y: y, height: h, nextX: padding + w + padding))
        return SIMD2(padding, y)
    }

    /// Enlarges the packing area. Shrinking is not supported.
    public mutating func grow(toWidth newWidth: Int, height newHeight: Int) {
        width = max(width, newWidth)
        height = max(height, newHeight)
    }

    public mutating func reset() {
        shelves.removeAll()
    }

    /// Fraction of the atlas area covered by shelves, for diagnostics.
    public var occupancy: Double {
        guard width > 0, height > 0 else { return 0 }
        let used = shelves.reduce(0) { $0 + $1.height * $1.nextX }
        return Double(used) / Double(width * height)
    }
}
