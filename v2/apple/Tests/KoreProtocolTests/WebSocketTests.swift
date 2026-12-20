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

final class WebSocketTests: XCTestCase {
    /// The M2 daemon's welcome to a new client, as `accept_hello` builds it.
    let welcome = #"{"t":"welcome","protocol":"kore.control.v2","api_revision":1,"api_server_revision":1,"api_min_revision":1,"limits":{"max_message_bytes":1048576,"event_backlog_bytes":8388608},"client":{"id":"client:0193","reconnect_token":"tok-a","resumed":false},"host_id":"host","node_id":"node","boot_id":"boot_0123456789ab","features":["federation","snapshot.ghostty.v1"]}"#
    let hello = KoreControlHello(client: .init(clientKind: "macos", name: "kore-apple", instanceID: "mac-0123456789ab"))

    private func json(_ message: URLSessionWebSocketTask.Message?) throws -> [String: Any] {
        guard case .string(let text) = message else { throw TestError.failed }
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any])
    }

    func testHelloIsTheFirstFrameAndWelcomeTheFirstEvent() async throws {
        let mock = MockSocket()
        let client = KoreWebSocket(transport: mock)
        let stream = try await client.start(hello: hello)
        // Queued right behind hello, before any server frame.
        try await client.subscribe(id: "a", subID: 7, nodeIP: "node", name: "shell", sinceSeq: 42, wantScrollback: true)
        let sent = await mock.sent
        XCTAssertEqual(sent.count, 2)
        let first = try json(sent.first)
        XCTAssertEqual(first["t"] as? String, "hello")
        XCTAssertEqual(first["api_revision"] as? Int, 1)
        XCTAssertEqual(first["api_min_revision"] as? Int, 1)
        XCTAssertNil(first["reconnect_token"])
        XCTAssertNil(first["last_seq"])
        XCTAssertNil(first["client_id"], "no v2.0 hello fields")
        XCTAssertNil(first["protocol_version"])
        let info = try XCTUnwrap(first["client"] as? [String: Any])
        XCTAssertEqual(info["kind"] as? String, "app")
        XCTAssertEqual(info["platform"] as? String, "macos")
        XCTAssertEqual(info["name"] as? String, "kore-apple")
        XCTAssertEqual(info["instance_id"] as? String, "mac-0123456789ab")
        XCTAssertEqual(try json(sent[1])["t"] as? String, "sub")

        await mock.push(.string(welcome))
        await mock.push(.string(#"{"t":"geom","id":"a","cols":80,"rows":24}"#))
        let binary = BinaryFrame(type: .termData, subID: 7, seq: 42, payload: Data([0, 255])).encode()
        await mock.push(.data(binary))
        var iterator = stream.makeAsyncIterator()
        guard case .welcome(let value) = try await iterator.next() else { return XCTFail("missing welcome") }
        XCTAssertEqual(value.protocolName, "kore.control.v2")
        XCTAssertEqual(value.apiRevision, 1)
        XCTAssertEqual(value.apiServerRevision, 1)
        XCTAssertEqual(value.bootID, "boot_0123456789ab")
        XCTAssertEqual(value.hostID, "host")
        XCTAssertEqual(value.nodeID, "node")
        XCTAssertEqual(value.client, .init(id: "client:0193", reconnectToken: "tok-a", resumed: false))
        XCTAssertEqual(value.limits, .init(maxMessageBytes: 1_048_576, eventBacklogBytes: 8_388_608))
        XCTAssertEqual(value.features, ["federation", "snapshot.ghostty.v1"])
        guard case .text(let text) = try await iterator.next() else { return XCTFail("missing text") }
        XCTAssertTrue(text.contains("geom"))
        let event = try await iterator.next()
        XCTAssertEqual(event, .binary(binary))

        try await client.focus(id: "a")
        try await client.sendInput(subID: 7, clientSeq: 99, bytes: Data([0, 255]))
        try await client.unsubscribe(id: "a")
        try await client.request(KoreControlRequest(id: "r1", method: "server.whoami"))
        let messages = await mock.sent
        XCTAssertEqual(messages.count, 6)
        let sub = try json(messages[1])
        XCTAssertEqual(sub["sub_id"] as? Int, 7)
        XCTAssertEqual(sub["node_ip"] as? String, "node")
        XCTAssertEqual(sub["since_seq"] as? Int, 42)
        XCTAssertEqual(sub["want_scrollback"] as? Bool, true)
        XCTAssertNil(sub["layout"], "M2 removed sub.layout")
        guard case .data(let input) = messages[3] else { return XCTFail("input is binary") }
        XCTAssertEqual(try BinaryFrame.decode(input), BinaryFrame(type: .termInput, subID: 7, seq: 99, payload: Data([0, 255])))
        let request = try json(messages[5])
        XCTAssertEqual(request["t"] as? String, "request")
        XCTAssertEqual(request["id"] as? String, "r1")
        XCTAssertEqual(request["method"] as? String, "server.whoami")
        await client.close()
        let end = try await iterator.next()
        XCTAssertNil(end)
    }

    func testResumeHelloCarriesTokenAndLastSeq() async throws {
        let mock = MockSocket()
        let client = KoreWebSocket(transport: mock)
        var resume = hello
        resume.reconnectToken = "tok-a"
        resume.lastSeq = 41
        resume.features = [KoreControl.featureSnapshotGhosttyV1]
        let stream = try await client.start(hello: resume)
        let deadline = Date().addingTimeInterval(5)
        while await mock.sent.isEmpty, Date() < deadline { try await Task.sleep(nanoseconds: 1_000_000) }
        let first = try json(await mock.sent.first)
        _ = stream
        XCTAssertEqual(first["reconnect_token"] as? String, "tok-a")
        XCTAssertEqual(first["last_seq"] as? Int, 41)
        XCTAssertEqual(first["features"] as? [String], ["snapshot.ghostty.v1"])
        await client.close()
    }

    func testAnythingButWelcomeFirstFailsTheConnection() async throws {
        for first in [#"{"t":"hello","version":"v2","host_id":"host","node_ip":"10.0.0.1","proto":2,"client_id":"client"}"#,
                      #"{"t":"pong","ts":1}"#, "{}", "not json"] {
            let mock = MockSocket()
            let client = KoreWebSocket(transport: mock)
            do { try await client.focus(id: "a"); XCTFail() } catch { XCTAssertEqual(error as? KoreWebSocketError, .notStarted) }
            let stream = try await client.start(hello: hello)
            do { _ = try await client.start(hello: hello); XCTFail() } catch { XCTAssertEqual(error as? KoreWebSocketError, .alreadyStarted) }
            await mock.push(.string(first))
            var iterator = stream.makeAsyncIterator()
            do { _ = try await iterator.next(); XCTFail(first) } catch { XCTAssertEqual(error as? KoreWebSocketError, .invalidWelcome, first) }
            do { try await client.focus(id: "a"); XCTFail() } catch { XCTAssertEqual(error as? KoreWebSocketError, .closed) }
            await client.close()
        }
    }

    func testUnknownTextAfterTheWelcomeIsPassedOnNotFatal() async throws {
        let mock = MockSocket()
        let client = KoreWebSocket(transport: mock)
        let stream = try await client.start(hello: hello)
        await mock.push(.string(welcome))
        await mock.push(.string(#"{"t":"something_new","x":1}"#))
        await mock.push(.string(welcome))
        await mock.push(.string(#"{"t":"pong","ts":2}"#))
        var iterator = stream.makeAsyncIterator()
        guard case .welcome = try await iterator.next() else { return XCTFail("missing welcome") }
        let unknown = try await iterator.next()
        XCTAssertEqual(unknown, .text(#"{"t":"something_new","x":1}"#))
        let second = try await iterator.next()
        XCTAssertEqual(second, .text(welcome), "a second welcome is plain text")
        let pong = try await iterator.next()
        XCTAssertEqual(pong, .text(#"{"t":"pong","ts":2}"#))
        await client.close()
    }

    func testUnsupportedProtocolInvalidIdentityAndSendFailure() async throws {
        let mock = MockSocket()
        let client = KoreWebSocket(transport: mock)
        let stream = try await client.start(hello: hello)
        await mock.push(.string(welcome.replacingOccurrences(of: "kore.control.v2", with: "rex.control.v1")))
        var iterator = stream.makeAsyncIterator()
        do { _ = try await iterator.next(); XCTFail() } catch { XCTAssertEqual(error as? KoreWebSocketError, .unsupportedProtocol("rex.control.v1")) }

        for bad in ["", String(repeating: "a", count: 65), "tab\tid"] {
            let client = KoreWebSocket(transport: MockSocket())
            var badHello = hello
            badHello.client.instanceID = bad
            do { _ = try await client.start(hello: badHello); XCTFail(bad) }
            catch { XCTAssertEqual(error as? KoreWebSocketError, .invalidClientIdentity) }
        }

        let mock2 = MockSocket()
        await mock2.setSendFails()
        let client2 = KoreWebSocket(transport: mock2)
        let stream2 = try await client2.start(hello: hello)
        var iterator2 = stream2.makeAsyncIterator()
        do { _ = try await iterator2.next(); XCTFail() } catch { XCTAssertTrue(error is TestError, "a failed hello fails the connection") }
        do { try await client2.sendInput(subID: 1, clientSeq: 1, bytes: Data([1])); XCTFail() } catch {}
        let sent = await mock2.sent
        XCTAssertTrue(sent.isEmpty)
    }

    func testServerCloseIsReported() {
        let error = KoreWebSocketError.serverClosed(code: 1008, reason: "hello timeout")
        XCTAssertEqual(error.localizedDescription, "closed by server (1008 hello timeout)")
    }
}
