import Foundation
import XCTest
import zlib
@testable import KoreProtocol

final class SnapshotTests: XCTestCase {
    private let json = #"{"size":{"cols":120,"rows":36,"pixel_w":960,"pixel_h":576},"cursor":{"x":4,"y":31,"visible":true,"style":0},"mode_bits":10,"seq":9999,"scrollback_lines":1200,"title":"claude — kore","cwd":"/tmp/proj","viewport_ansi":"line\r\n","scrollback_ansi":"history"}"#

    private func envelope(_ body: Data, flags: UInt8 = 0) -> Data {
        let crc = body.withUnsafeBytes { ptr in crc32(crc32(0, nil, 0), ptr.bindMemory(to: Bytef.self).baseAddress, uInt(ptr.count)) }
        return Data("KORESNP1".utf8) + Data([flags, UInt8(truncatingIfNeeded: crc >> 24), UInt8(truncatingIfNeeded: crc >> 16), UInt8(truncatingIfNeeded: crc >> 8), UInt8(truncatingIfNeeded: crc)]) + body
    }

    private func compress(_ bytes: Data) -> Data {
        var length = compressBound(uLong(bytes.count))
        var output = [UInt8](repeating: 0, count: Int(length))
        let status = bytes.withUnsafeBytes { input in
            compress2(&output, &length, input.bindMemory(to: Bytef.self).baseAddress, uLong(bytes.count), Z_BEST_SPEED)
        }
        XCTAssertEqual(status, Z_OK)
        return Data(output.prefix(Int(length)))
    }

    func testUncompressedAndZlib() throws {
        let body = Data(json.utf8)
        for flags: UInt8 in [0, 1, 0x80, 0x81] {
            let snapshot = try ViewportSnapshot.decode(envelope(flags & 1 == 1 ? compress(body) : body, flags: flags))
            XCTAssertEqual(snapshot.size.cols, 120)
            XCTAssertEqual(snapshot.size.pixelW, 960)
            XCTAssertEqual(snapshot.cursor.y, 31)
            XCTAssertTrue(snapshot.cursor.visible)
            XCTAssertEqual(snapshot.modeBits, 10)
            XCTAssertEqual(snapshot.seq, 9999)
            XCTAssertEqual(snapshot.scrollbackLines, 1200)
            XCTAssertEqual(snapshot.title, "claude — kore")
            XCTAssertEqual(snapshot.cwd, "/tmp/proj")
            XCTAssertEqual(snapshot.viewportANSI, "line\r\n")
            XCTAssertEqual(snapshot.scrollbackANSI, "history")
        }
    }

    func testDefaultsAndIntegerExtremes() throws {
        let body = #"{"size":{"cols":65535,"rows":0},"cursor":{"x":0,"y":65535,"visible":false,"style":255},"mode_bits":4294967295,"seq":18446744073709551615,"scrollback_lines":18446744073709551615,"viewport_ansi":""}"#
        let snapshot = try ViewportSnapshot.decode(envelope(Data(body.utf8)))
        XCTAssertEqual(snapshot.size.pixelW, 0)
        XCTAssertEqual(snapshot.size.pixelH, 0)
        XCTAssertEqual(snapshot.title, "")
        XCTAssertEqual(snapshot.cwd, "")
        XCTAssertEqual(snapshot.scrollbackANSI, "")
        XCTAssertEqual(snapshot.seq, .max)
        XCTAssertEqual(snapshot.scrollbackLines, .max)
    }

    func testTruncatedHeaderMagicAndCRC() {
        for size in 0..<13 {
            XCTAssertThrowsError(try ViewportSnapshot.decode(Data(repeating: 0, count: size))) { XCTAssertEqual($0 as? SnapshotError, .tooShort(size)) }
        }
        var packet = envelope(Data(json.utf8))
        packet[0] ^= 1
        XCTAssertThrowsError(try ViewportSnapshot.decode(packet)) { XCTAssertEqual($0 as? SnapshotError, .badMagic) }
        packet = envelope(Data(json.utf8))
        packet[packet.count - 1] ^= 1
        XCTAssertThrowsError(try ViewportSnapshot.decode(packet)) {
            guard case .crcMismatch = $0 as? SnapshotError else { return XCTFail("\($0)") }
        }
        let known = envelope(Data("123456789".utf8))
        XCTAssertEqual(Array(known[9..<13]), [0xcb, 0xf4, 0x39, 0x26])
    }

    func testInvalidAndTruncatedCompressedStream() {
        let compressed = compress(Data(json.utf8))
        for length in 0..<compressed.count {
            XCTAssertThrowsError(try ViewportSnapshot.decode(envelope(Data(compressed.prefix(length)), flags: 1)), "length \(length)")
        }
        XCTAssertThrowsError(try ViewportSnapshot.decode(envelope(Data([1,2,3,4]), flags: 1)))
        var broken = compressed
        broken[broken.count - 1] ^= 1
        XCTAssertThrowsError(try ViewportSnapshot.decode(envelope(broken, flags: 1)))
    }

    func testJSONValidation() {
        let examples = [
            "{}", "not json", json.replacingOccurrences(of: "\"title\":\"claude — kore\"", with: "\"title\":null"),
            json.replacingOccurrences(of: "\"cols\":120", with: "\"cols\":65536"),
            json.replacingOccurrences(of: "\"seq\":9999", with: "\"seq\":-1"),
            json.replacingOccurrences(of: "\"style\":0", with: "\"style\":256"),
            json.replacingOccurrences(of: "\"visible\":true", with: "\"visible\":1")
        ]
        for example in examples { XCTAssertThrowsError(try ViewportSnapshot.decode(envelope(Data(example.utf8))), example) }
    }

    func testDecompressionLimit() throws {
        let prefix = #"{"size":{"cols":1,"rows":1},"cursor":{"x":0,"y":0,"visible":true,"style":0},"mode_bits":0,"seq":0,"scrollback_lines":0,"viewport_ansi":""#
        let suffix = #""}"#
        let limit = 32 * 1024 * 1024
        let overhead = prefix.utf8.count + suffix.utf8.count
        let exact = Data((prefix + String(repeating: "a", count: limit - overhead) + suffix).utf8)
        XCTAssertEqual(exact.count, limit)
        XCTAssertEqual(try ViewportSnapshot.decode(envelope(compress(exact), flags: 1)).viewportANSI.utf8.count, limit - overhead)
        var excessive = exact
        excessive.insert(97, at: excessive.count - suffix.utf8.count)
        XCTAssertThrowsError(try ViewportSnapshot.decode(envelope(compress(excessive), flags: 1))) { XCTAssertEqual($0 as? SnapshotError, .decompressedTooLarge) }
    }

    func testSnapshotInFrameAndSlicedData() throws {
        let packet = envelope(Data(json.utf8))
        let frame = BinaryFrame(type: .termViewport, subID: 7, seq: 9999, payload: packet)
        let encoded = frame.encode()
        let wrapped = Data([99]) + encoded + Data([99])
        let decoded = try BinaryFrame.decode(wrapped.dropFirst().dropLast())
        XCTAssertEqual(try ViewportSnapshot.decode(decoded.payload).seq, decoded.seq)
        let wrappedPacket = Data([0]) + packet + Data([0])
        XCTAssertEqual(try ViewportSnapshot.decode(wrappedPacket.dropFirst().dropLast()).title, "claude — kore")
    }
}
