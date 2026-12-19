import Foundation
import zlib

public struct PaneSize: Decodable, Equatable, Sendable {
    public let cols: UInt16
    public let rows: UInt16
    public let pixelW: UInt16
    public let pixelH: UInt16

    enum CodingKeys: String, CodingKey { case cols, rows, pixelW = "pixel_w", pixelH = "pixel_h" }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        cols = try c.decode(UInt16.self, forKey: .cols)
        rows = try c.decode(UInt16.self, forKey: .rows)
        pixelW = try c.contains(.pixelW) ? c.decode(UInt16.self, forKey: .pixelW) : 0
        pixelH = try c.contains(.pixelH) ? c.decode(UInt16.self, forKey: .pixelH) : 0
    }
}

public struct CursorState: Decodable, Equatable, Sendable {
    public let x: UInt16
    public let y: UInt16
    public let visible: Bool
    public let style: UInt8
}

public struct ViewportSnapshot: Decodable, Equatable, Sendable {
    public let size: PaneSize
    public let cursor: CursorState
    public let modeBits: UInt32
    public let seq: UInt64
    public let scrollbackLines: UInt64
    /// Monotonic index of the oldest scrollback line the daemon keeps,
    /// within `scrollbackEpoch` (PROTOCOL_V2 §2.6). Nil from daemons that
    /// predate monotonic scrollback coordinates.
    public let scrollbackBaseLine: UInt64?
    /// Scrollback coordinate epoch, from 1; nil (or 0) from older daemons.
    /// Line indices of different epochs are unrelated.
    public let scrollbackEpoch: UInt64?
    public let title: String
    public let cwd: String
    public let viewportANSI: String
    public let scrollbackANSI: String

    enum CodingKeys: String, CodingKey {
        case size, cursor, modeBits = "mode_bits", seq, scrollbackLines = "scrollback_lines"
        case scrollbackBaseLine = "scrollback_base_line", scrollbackEpoch = "scrollback_epoch"
        case title, cwd, viewportANSI = "viewport_ansi", scrollbackANSI = "scrollback_ansi"
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        size = try c.decode(PaneSize.self, forKey: .size)
        cursor = try c.decode(CursorState.self, forKey: .cursor)
        modeBits = try c.decode(UInt32.self, forKey: .modeBits)
        seq = try c.decode(UInt64.self, forKey: .seq)
        scrollbackLines = try c.decode(UInt64.self, forKey: .scrollbackLines)
        scrollbackBaseLine = try c.decodeIfPresent(UInt64.self, forKey: .scrollbackBaseLine)
        // The daemon's serde default is 0 for "unknown"; real epochs start at 1.
        scrollbackEpoch = try c.decodeIfPresent(UInt64.self, forKey: .scrollbackEpoch).flatMap { $0 == 0 ? nil : $0 }
        title = try c.contains(.title) ? c.decode(String.self, forKey: .title) : ""
        cwd = try c.contains(.cwd) ? c.decode(String.self, forKey: .cwd) : ""
        viewportANSI = try c.decode(String.self, forKey: .viewportANSI)
        scrollbackANSI = try c.contains(.scrollbackANSI) ? c.decode(String.self, forKey: .scrollbackANSI) : ""
    }

    public static func decode(_ raw: Data) throws -> ViewportSnapshot {
        guard raw.count >= 13 else { throw SnapshotError.tooShort(raw.count) }
        let header = [UInt8](raw.prefix(13))
        guard Array(header[0..<8]) == Array("KORESNP1".utf8) else { throw SnapshotError.badMagic }
        let expected = header[9..<13].reduce(UInt32(0)) { ($0 << 8) | UInt32($1) }
        let body = Data(raw.dropFirst(13))
        let actual = snapshotCRC32(body)
        guard actual == expected else { throw SnapshotError.crcMismatch(expected: expected, actual: actual) }
        let json = header[8] & 1 != 0 ? try inflateSnapshot(body) : body
        return try JSONDecoder().decode(ViewportSnapshot.self, from: json)
    }
}

public enum SnapshotError: Error, Equatable {
    case tooShort(Int)
    case badMagic
    case crcMismatch(expected: UInt32, actual: UInt32)
    case invalidCompression(Int32)
    case decompressedTooLarge
}

private let maxDecompressed = 32 * 1024 * 1024

private func snapshotCRC32(_ data: Data) -> UInt32 {
    var crc = crc32(0, nil, 0)
    data.withUnsafeBytes { bytes in
        var offset = 0
        while offset < bytes.count {
            let length = min(bytes.count - offset, Int(UInt32.max))
            crc = crc32(crc, bytes.baseAddress!.advanced(by: offset).assumingMemoryBound(to: Bytef.self), uInt(length))
            offset += length
        }
    }
    return UInt32(truncatingIfNeeded: crc)
}

private func inflateSnapshot(_ data: Data) throws -> Data {
    var stream = z_stream()
    let initialized = inflateInit_(&stream, ZLIB_VERSION, Int32(MemoryLayout<z_stream>.size))
    guard initialized == Z_OK else { throw SnapshotError.invalidCompression(initialized) }
    defer { inflateEnd(&stream) }
    var result = Data()
    var chunk = [UInt8](repeating: 0, count: 64 * 1024)
    try data.withUnsafeBytes { input in
        var offset = 0
        while true {
            if stream.avail_in == 0 && offset < input.count {
                let count = min(input.count - offset, Int(UInt32.max))
                stream.next_in = UnsafeMutablePointer(mutating: input.baseAddress!.advanced(by: offset).assumingMemoryBound(to: Bytef.self))
                stream.avail_in = uInt(count)
                offset += count
            }
            let previousIn = stream.avail_in
            let status: Int32 = chunk.withUnsafeMutableBytes { output in
                stream.next_out = output.baseAddress!.assumingMemoryBound(to: Bytef.self)
                stream.avail_out = uInt(output.count)
                return inflate(&stream, Z_NO_FLUSH)
            }
            let produced = chunk.count - Int(stream.avail_out)
            guard produced <= maxDecompressed - result.count else { throw SnapshotError.decompressedTooLarge }
            result.append(contentsOf: chunk.prefix(produced))
            if status == Z_STREAM_END { break }
            guard status == Z_OK, produced > 0 || previousIn != stream.avail_in else {
                throw SnapshotError.invalidCompression(status)
            }
        }
    }
    return result
}
