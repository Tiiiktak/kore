import XCTest
@testable import KoreProtocol

final class ConnectionTests: XCTestCase {
    func testBearerAndProxyPrefix() throws {
        let endpoint = try KoreEndpoint(baseURL: XCTUnwrap(URL(string: "https://example.test/proxy/")), token: " secret ")
        let request = try endpoint.request(path: "/api/v2/blocks?node_ip=10.1.1.1")
        XCTAssertEqual(request.url?.absoluteString, "https://example.test/proxy/api/v2/blocks?node_ip=10.1.1.1")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer secret")
        XCTAssertFalse(request.url!.absoluteString.contains("secret"))
        let ws = try endpoint.webSocketRequest()
        XCTAssertEqual(ws.url?.absoluteString, "wss://example.test/proxy/ws")
        XCTAssertEqual(ws.value(forHTTPHeaderField: "Authorization"), "Bearer secret")
    }

    func testRejectsCredentialAndAuthorityInjection() throws {
        for value in ["file:///tmp/foo", "https://user:pass@example.test", "https://example.test/?token=x"] {
            XCTAssertThrowsError(try KoreEndpoint(baseURL: XCTUnwrap(URL(string: value)), token: ""))
        }
        let endpoint = try KoreEndpoint(baseURL: XCTUnwrap(URL(string: "http://example.test")), token: "")
        for path in ["https://attacker.test", "//attacker.test", "/ws#fragment"] {
            XCTAssertThrowsError(try endpoint.request(path: path))
        }
    }
}
