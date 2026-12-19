import Foundation

public let wireVersion: UInt8 = 1
public let wireHeaderLength = 12

public enum FrameType: UInt8, CaseIterable, Sendable {
    case termData = 1, termViewport, termInput, termResize, termResumeAck
    case termScrollback, termScrollbackReq, termEvent, pingPong
}

public enum FrameFlags {
    public static let none: UInt8 = 0
    public static let zlibCompressed: UInt8 = 1
    public static let pongReply: UInt8 = 2
}

public enum WireError: Error, Equatable {
    case tooShort(Int)
    case badVersion(UInt8)
    case unknownType(UInt8)
}

/// The wire header has no flags field. As in kore-proto, encoding discards
/// flags and decoding always sets them to zero.
public struct BinaryFrame: Equatable, Sendable {
    public var type: FrameType
    public var flags: UInt8
    public var subID: UInt16
    public var seq: UInt64
    public var payload: Data

    public init(type: FrameType, flags: UInt8 = FrameFlags.none, subID: UInt16, seq: UInt64, payload: Data) {
        self.type = type
        self.flags = flags
        self.subID = subID
        self.seq = seq
        self.payload = payload
    }

    public func encode() -> Data {
        var bytes: [UInt8] = [wireVersion, type.rawValue, UInt8(subID >> 8), UInt8(truncatingIfNeeded: subID)]
        for shift in stride(from: 56, through: 0, by: -8) {
            bytes.append(UInt8(truncatingIfNeeded: seq >> shift))
        }
        var data = Data(bytes)
        data.append(payload)
        return data
    }

    public static func decode(_ raw: Data) throws -> BinaryFrame {
        guard raw.count >= wireHeaderLength else { throw WireError.tooShort(raw.count) }
        let bytes = [UInt8](raw.prefix(wireHeaderLength))
        guard bytes[0] == wireVersion else { throw WireError.badVersion(bytes[0]) }
        guard let type = FrameType(rawValue: bytes[1]) else { throw WireError.unknownType(bytes[1]) }
        let subID = UInt16(bytes[2]) << 8 | UInt16(bytes[3])
        let seq = bytes[4..<12].reduce(UInt64(0)) { ($0 << 8) | UInt64($1) }
        return BinaryFrame(type: type, subID: subID, seq: seq, payload: Data(raw.dropFirst(wireHeaderLength)))
    }
}
