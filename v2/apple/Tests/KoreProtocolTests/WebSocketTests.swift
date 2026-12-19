import Foundation
import XCTest
@testable import KoreProtocol

private actor MockSocket: KoreSocketTransport {
    nonisolated func start() {}
    nonisolated func cancel() { Task { await stop() } }
    var sent: [URLSessionWebSocketTask.Message] = []
    var incoming: [URLSessionWebSocketTask.Message] = []
    var waiter: CheckedContinuation<URLSessionWebSocketTask.Message, Error>?
    var stopped = false
    var sendFails = false
    func send(_ message: URLSessionWebSocketTask.Message) async throws {
        if sendFails { throw TestError.failed }
        sent.append(message)
    }
    func receive() async throws -> URLSessionWebSocketTask.Message {
        if !incoming.isEmpty { return incoming.removeFirst() }
        if stopped { throw CancellationError() }
        return try await withCheckedThrowingContinuation { waiter = $0 }
    }
    func push(_ message: URLSessionWebSocketTask.Message) {
        if let waiter { self.waiter = nil; waiter.resume(returning: message) }
        else { incoming.append(message) }
    }
    func stop() { stopped = true; waiter?.resume(throwing: CancellationError()); waiter = nil }
    func setSendFails() { sendFails = true }
}
private enum TestError: Error { case failed }

@available(macOS 12.0, iOS 15.0, tvOS 15.0, watchOS 8.0, *)
final class WebSocketTests: XCTestCase {
    let hello = #"{"t":"hello","version":"v2","host_id":"host","node_ip":"10.0.0.1","proto":2,"client_id":"client"}"#

    func testMessagesAndOrderedEvents() async throws {
        let mock = MockSocket()
        let client = KoreWebSocket(transport: mock)
        let stream = try await client.start()
        await mock.push(.string(hello))
        await mock.push(.string(#"{"t":"geom","id":"a","cols":80,"rows":24}"#))
        let binary = BinaryFrame(type: .termData, subID: 7, seq: 42, payload: Data([0, 255])).encode()
        await mock.push(.data(binary))
        var iterator = stream.makeAsyncIterator()
        guard case .hello(let value) = try await iterator.next() else { return XCTFail("missing hello") }
        XCTAssertEqual(value.clientID, "client")
        XCTAssertNil(value.clientKind)
        XCTAssertNil(value.bootID)
        guard case .text(let text) = try await iterator.next() else { return XCTFail("missing text") }
        XCTAssertTrue(text.contains("geom"))
        let event = try await iterator.next()
        XCTAssertEqual(event, .binary(binary))
        try await client.subscribe(id: "a", subID: 7, nodeIP: "node", name: "shell", sinceSeq: 42, wantScrollback: true)
        try await client.focus(id: "a")
        try await client.sendInput(subID: 7, clientSeq: 99, bytes: Data([0, 255]))
        try await client.unsubscribe(id: "a")
        let messages = await mock.sent
        XCTAssertEqual(messages.count, 4)
        guard case .string(let sub) = messages[0], case .string(let focus) = messages[1],
              case .data(let input) = messages[2], case .string(let unsub) = messages[3] else { return XCTFail("wrong message types") }
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(sub.utf8)) as? [String: Any])
        XCTAssertEqual(json["t"] as? String, "sub")
        XCTAssertEqual(json["sub_id"] as? Int, 7)
        XCTAssertEqual(json["node_ip"] as? String, "node")
        XCTAssertEqual(json["since_seq"] as? Int, 42)
        XCTAssertEqual(json["want_scrollback"] as? Bool, true)
        XCTAssertTrue(focus.contains("focus")); XCTAssertTrue(unsub.contains("unsub"))
        XCTAssertEqual(try BinaryFrame.decode(input), BinaryFrame(type: .termInput, subID: 7, seq: 99, payload: Data([0, 255])))
        await client.close()
        let end = try await iterator.next()
        XCTAssertNil(end)
    }

    func testInvalidHelloAndLifecycle() async throws {
        let mock = MockSocket()
        let client = KoreWebSocket(transport: mock)
        do { try await client.focus(id: "a"); XCTFail() } catch { XCTAssertEqual(error as? KoreWebSocketError, .notStarted) }
        let stream = try await client.start()
        do { _ = try await client.start(); XCTFail() } catch { XCTAssertEqual(error as? KoreWebSocketError, .alreadyStarted) }
        await mock.push(.string("{}"))
        var iterator = stream.makeAsyncIterator()
        do { _ = try await iterator.next(); XCTFail() } catch { XCTAssertEqual(error as? KoreWebSocketError, .invalidHello) }
        do { try await client.focus(id: "a"); XCTFail() } catch { XCTAssertEqual(error as? KoreWebSocketError, .closed) }
        await client.close()
    }

    func testIdentityHandshakeAndServerConfirmation() async throws {
        let mock = MockSocket()
        let client = KoreWebSocket(transport: mock)
        let stream = try await client.start()
        await mock.push(.string(hello))
        var iterator = stream.makeAsyncIterator()
        _ = try await iterator.next()
        try await client.bindIdentity("apple-client-1", kind: "macos")
        // The bind is sent as the first client frame after the initial server
        // hello; let the reader process the probe before the confirmation arrives.
        try await Task.sleep(nanoseconds: 50_000_000)
        let preConfirmation = await mock.sent
        let identityFrame = preConfirmation.first { message -> Bool in
            guard case .string(let text) = message,
                  let data = text.data(using: .utf8),
                  let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return false }
            return object["t"] as? String == "hello" && object["client_id"] as? String == "apple-client-1"
        }
        guard case .string(let raw) = identityFrame else { return XCTFail("missing handshake") }
        // The daemon binds the first hello on a connection, so the identity
        // frame must be the first hello the client sends; a bare probe would
        // pin a temporary ws_* identity.
        let firstHello = preConfirmation.first { message -> Bool in
            guard case .string(let text) = message,
                  let object = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any] else { return false }
            return object["t"] as? String == "hello"
        }
        XCTAssertEqual(firstHello.flatMap { if case .string(let t) = $0 { return t } else { return nil } }, raw)
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any])
        XCTAssertEqual(json["client_id"] as? String, "apple-client-1")
        XCTAssertEqual(json["client_kind"] as? String, "macos")
        XCTAssertEqual(json["protocol_version"] as? Int, 2)
        await mock.push(.string(hello.replacingOccurrences(of: "\"client_id\":\"client\"", with: "\"client_id\":\"apple-client-1\",\"boot_id\":\"boot_1\"")))
        guard case .hello(let confirmed) = try await iterator.next() else { return XCTFail("missing confirmation") }
        XCTAssertEqual(confirmed.clientID, "apple-client-1")
        XCTAssertEqual(confirmed.bootID, "boot_1")
        // A second probe must not re-key the established connection's identity.
        await mock.push(.string(#"{"t":"hello","version":"v2","host_id":"host","node_ip":"10.0.0.1","proto":2,"client_id":"attacker","dedup_client_id":"apple-client-1","boot_id":"boot_1"}"#))
        guard case .hello(let probed) = try await iterator.next() else { return XCTFail("missing probe hello") }
        XCTAssertEqual(probed.dedupClientID, "apple-client-1")
        do { try await client.bindIdentity("bad id", kind: "macos"); XCTFail() }
        catch { XCTAssertEqual(error as? KoreWebSocketError, .invalidClientIdentity) }
        await client.close()
    }

    func testUnsupportedProtocolAndSendFailure() async throws {
        let mock = MockSocket()
        let client = KoreWebSocket(transport: mock)
        let stream = try await client.start()
        await mock.push(.string(hello.replacingOccurrences(of: "\"proto\":2", with: "\"proto\":3")))
        var iterator = stream.makeAsyncIterator()
        do { _ = try await iterator.next(); XCTFail() } catch { XCTAssertEqual(error as? KoreWebSocketError, .unsupportedProtocol(3)) }
        let mock2 = MockSocket()
        let client2 = KoreWebSocket(transport: mock2)
        let stream2 = try await client2.start()
        await mock2.push(.string(hello))
        var iterator2 = stream2.makeAsyncIterator()
        guard case .hello = try await iterator2.next() else { return XCTFail("missing hello") }
        await mock2.setSendFails()
        do { try await client2.sendInput(subID: 1, clientSeq: 1, bytes: Data([1])); XCTFail() } catch { XCTAssertTrue(error is TestError) }
        do { _ = try await iterator2.next(); XCTFail() } catch { XCTAssertTrue(error is TestError) }
        let sent = await mock2.sent
        XCTAssertTrue(sent.isEmpty)
    }
}
