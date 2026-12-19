import XCTest
@testable import KoreProtocol

final class AutoConnectTests: XCTestCase {
    private var directory: URL!

    override func setUpWithError() throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("kore-autoconnect-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: directory)
    }

    private func file(_ name: String, _ contents: String, mode: Int = 0o600) throws -> String {
        let url = directory.appendingPathComponent(name)
        try Data(contents.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: url.path)
        return url.path
    }

    func testParsesOnlyLoopbackHTTPArguments() {
        let ok = KoreAutoConnect.parse(arguments: ["app", "-KoreAutoConnectURL", "http://127.0.0.1:18298",
                                                   "-KoreAutoConnectTokenFile", "/tmp/t"])
        XCTAssertEqual(ok?.url.absoluteString, "http://127.0.0.1:18298")
        XCTAssertEqual(ok?.tokenFile, "/tmp/t")
        XCTAssertNotNil(KoreAutoConnect.parse(arguments: ["-KoreAutoConnectURL", "https://localhost", "-KoreAutoConnectTokenFile", "t"]))
        XCTAssertNotNil(KoreAutoConnect.parse(arguments: ["-KoreAutoConnectURL", "http://[::1]:8", "-KoreAutoConnectTokenFile", "t"]))
        XCTAssertNil(KoreAutoConnect.parse(arguments: ["-KoreAutoConnectURL", "http://10.0.0.5:8198", "-KoreAutoConnectTokenFile", "t"]),
                     "a non-loopback host is refused")
        XCTAssertNil(KoreAutoConnect.parse(arguments: ["-KoreAutoConnectURL", "ftp://127.0.0.1", "-KoreAutoConnectTokenFile", "t"]))
        XCTAssertNil(KoreAutoConnect.parse(arguments: ["-KoreAutoConnectURL", "http://127.0.0.1"]), "a token file is required")
        XCTAssertNil(KoreAutoConnect.parse(arguments: ["-KoreAutoConnectURL", "http://127.0.0.1", "-KoreAutoConnectTokenFile", "-x"]))
        XCTAssertNil(KoreAutoConnect.parse(arguments: []))
        XCTAssertFalse(KoreAutoConnect.isLoopback("127.0.0.1.evil.com"))
    }

    func testReadsAOneLineOwnerOnlyToken() throws {
        XCTAssertEqual(try KoreAutoConnect.readTokenSync(at: try file("a", "secret-token\n")), "secret-token")
        XCTAssertEqual(try KoreAutoConnect.readTokenSync(at: try file("b", "secret-token")), "secret-token")
    }

    func testRejectsUnsafeTokenFiles() throws {
        XCTAssertThrowsError(try KoreAutoConnect.readTokenSync(at: try file("shared", "t", mode: 0o644))) {
            XCTAssertEqual($0 as? KoreAutoConnect.TokenError, .sharedPermissions)
        }
        XCTAssertThrowsError(try KoreAutoConnect.readTokenSync(at: try file("empty", "\n"))) {
            XCTAssertEqual($0 as? KoreAutoConnect.TokenError, .empty)
        }
        XCTAssertThrowsError(try KoreAutoConnect.readTokenSync(at: try file("lines", "a\nb\n"))) {
            XCTAssertEqual($0 as? KoreAutoConnect.TokenError, .multipleLines)
        }
        XCTAssertThrowsError(try KoreAutoConnect.readTokenSync(at: try file("big", String(repeating: "x", count: 5000)))) {
            XCTAssertEqual($0 as? KoreAutoConnect.TokenError, .tooLarge)
        }
        let target = try file("target", "t")
        let link = directory.appendingPathComponent("link").path
        try FileManager.default.createSymbolicLink(atPath: link, withDestinationPath: target)
        XCTAssertThrowsError(try KoreAutoConnect.readTokenSync(at: link)) {
            XCTAssertEqual($0 as? KoreAutoConnect.TokenError, .notRegularFile)
        }
        XCTAssertThrowsError(try KoreAutoConnect.readTokenSync(at: directory.path)) {
            XCTAssertEqual($0 as? KoreAutoConnect.TokenError, .notRegularFile)
        }
        XCTAssertThrowsError(try KoreAutoConnect.readTokenSync(at: directory.appendingPathComponent("missing").path)) {
            XCTAssertEqual($0 as? KoreAutoConnect.TokenError, .unreadable)
        }
    }
}
