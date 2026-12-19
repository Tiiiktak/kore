import Foundation
import XCTest
@testable import KoreProtocol

final class WireTests: XCTestCase {
    func testGoldenFrameAndRoundTrip() throws {
        let frame = BinaryFrame(type: .termViewport, subID: 0x1234, seq: 0x0123456789abcdef, payload: Data([0, 255, 42]))
        let bytes = Data([1, 2, 0x12, 0x34, 1, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0, 255, 42])
        XCTAssertEqual(frame.encode(), bytes)
        XCTAssertEqual(try BinaryFrame.decode(bytes), frame)
    }

    func testAllTypesAndNumericExtremes() throws {
        for type in FrameType.allCases {
            for sub: UInt16 in [0, .max] {
                for seq: UInt64 in [0, .max] {
                    let frame = BinaryFrame(type: type, subID: sub, seq: seq, payload: Data())
                    XCTAssertEqual(try BinaryFrame.decode(frame.encode()), frame)
                }
            }
        }
    }

    func testTruncationAndValidationOrder() {
        for size in 0..<12 {
            XCTAssertThrowsError(try BinaryFrame.decode(Data(repeating: 0, count: size))) { XCTAssertEqual($0 as? WireError, .tooShort(size)) }
        }
        var bytes = [UInt8](repeating: 0, count: 12)
        bytes[0] = 2
        XCTAssertThrowsError(try BinaryFrame.decode(Data(bytes))) { XCTAssertEqual($0 as? WireError, .badVersion(2)) }
        bytes[0] = 1
        for type in [UInt8(0), 10, 255] {
            bytes[1] = type
            XCTAssertThrowsError(try BinaryFrame.decode(Data(bytes))) { XCTAssertEqual($0 as? WireError, .unknownType(type)) }
        }
    }

    func testFlagsAreNotOnWire() throws {
        let frame = BinaryFrame(type: .pingPong, flags: 255, subID: 2, seq: 3, payload: Data([7]))
        let decoded = try BinaryFrame.decode(frame.encode())
        XCTAssertEqual(decoded.flags, 0)
        XCTAssertEqual(decoded.payload, frame.payload)
    }

    func testDataSlice() throws {
        let frame = BinaryFrame(type: .termData, subID: 9, seq: 8, payload: Data([1,2]))
        let wrapped = Data([99]) + frame.encode() + Data([88])
        XCTAssertEqual(try BinaryFrame.decode(wrapped.dropFirst().dropLast()), frame)
    }
}
