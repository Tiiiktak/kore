import Foundation
import XCTest
@testable import KoreProtocol

final class ControlTests: XCTestCase {
    private let client = KoreControlHello.Client(clientKind: "ios", instanceID: "ios-0123456789ab")

    private func welcome(boot: String = "boot_1", token: String = "tok-1", resumed: Bool = false,
                         replayed: Bool? = nil, nextSeq: UInt64? = nil) -> KoreControlWelcome {
        KoreControlWelcome(client: .init(id: "client:1", reconnectToken: token, resumed: resumed,
                                         replayed: replayed, nextSeq: nextSeq),
                           hostID: "host", bootID: boot, features: ["snapshot.ghostty.v1"])
    }

    private func event(_ seq: UInt64, session: String = "session:1", type: String = "session_view_changed") -> KoreControlEvent {
        KoreControlEvent(seq: seq, type: "session_event", sessionID: session, sessionEventType: type)
    }

    private func bootstrapResponse(_ id: String, seq: UInt64, sessions: [String]) -> KoreControlResponse {
        let list = sessions.map { #"{"session_id":"\#($0)","label":"L\#($0)"}"# }.joined(separator: ",")
        let selected = sessions.first.map { #"{"session":{"session_id":"\#($0)","label":"L\#($0)"},"view":{}}"# } ?? "null"
        let payload = #"{"client_id":"client:1","server_status":{},"attach_all":{"sessions":[\#(list)]},"selected_session":\#(selected)}"#
        return KoreControlResponse(id: id, seq: seq, payload: Data(payload.utf8))
    }

    func testHelloShapeMatchesTheDaemon() throws {
        let hello = KoreControlHello(client: client, reconnectToken: "t", lastSeq: 9, features: ["snapshot.ghostty.v1"])
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(try hello.json().utf8)) as? [String: Any])
        XCTAssertEqual(object["t"] as? String, "hello")
        XCTAssertEqual(object["api_revision"] as? Int, 1)
        XCTAssertEqual(object["api_min_revision"] as? Int, 1)
        XCTAssertEqual(object["reconnect_token"] as? String, "t")
        XCTAssertEqual(object["last_seq"] as? Int, 9)
        XCTAssertEqual(object["features"] as? [String], ["snapshot.ghostty.v1"])
        XCTAssertEqual(object["client"] as? [String: String], ["kind": "app", "platform": "ios", "instance_id": "ios-0123456789ab"])
        XCTAssertEqual(KoreControlHello.Client(clientKind: "cli", instanceID: "x").kind, "cli")
        XCTAssertNil(KoreControlHello.Client(clientKind: "cli", instanceID: "x").platform)
    }

    func testWelcomeParsesTheDocExampleAndDefaults() throws {
        let doc = #"{"t":"welcome","protocol":"kore.control.v2","api_revision":1,"api_server_revision":1,"api_min_revision":1,"limits":{"max_message_bytes":1048576,"event_backlog_bytes":8388608},"client":{"id":"client:<uuid>","reconnect_token":"<new>","resumed":true,"replayed":true,"next_seq":42},"host_id":"<uuid>","node_id":"<uuid>","boot_id":"boot_0123456789ab","carriers":[{"carrier":"mosh-udp","port":60001,"subprotocols":["kore.data.terminal.ssp1"]}],"features":["federation"]}"#
        let w = try XCTUnwrap(KoreControlWelcome.parse(doc))
        XCTAssertEqual(w.client, .init(id: "client:<uuid>", reconnectToken: "<new>", resumed: true, replayed: true, nextSeq: 42))
        XCTAssertEqual(w.bootID, "boot_0123456789ab")
        XCTAssertEqual(w.features, ["federation"])
        // Rex's welcome has no event_backlog_bytes: 8 MiB is assumed.
        let minimal = #"{"t":"welcome","protocol":"kore.control.v2","api_revision":1,"api_min_revision":1,"limits":{"max_message_bytes":1},"client":{"id":"c","reconnect_token":"t","resumed":false},"host_id":"h","boot_id":"b"}"#
        let m = try XCTUnwrap(KoreControlWelcome.parse(minimal))
        XCTAssertEqual(m.limits.eventBacklogBytes, 8 * 1024 * 1024)
        XCTAssertEqual(m.features, [])
        XCTAssertNil(KoreControlWelcome.parse(#"{"t":"hello","proto":2}"#))
    }

    func testEventAndResponseFramesParse() throws {
        let frame = #"{"t":"event","seq":7,"payload":{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"session_label_changed","payload":{"label":"work"}}}}}"#
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(frame.utf8)) as? [String: Any])
        let e = try XCTUnwrap(KoreControlEvent(json: object))
        XCTAssertEqual(e.seq, 7)
        XCTAssertEqual(e.sessionID, "session:1")
        XCTAssertEqual(e.sessionEventType, "session_label_changed")
        XCTAssertEqual(e.snapshotScope, .session("session:1"))
        XCTAssertTrue(e.affectsLayout)
        let created = #"{"t":"event","seq":8,"payload":{"type":"session_created","payload":{"session":{"session_id":"session:2","label":"b"}}}}"#
        let c = try XCTUnwrap(KoreControlEvent(json: try XCTUnwrap(JSONSerialization.jsonObject(with: Data(created.utf8)) as? [String: Any])))
        XCTAssertEqual(c.sessionID, "session:2")
        XCTAssertEqual(c.snapshotScope, .sessionList)
        let unknown = KoreControlEvent(seq: 9, type: "something_new")
        XCTAssertNil(unknown.snapshotScope)
        XCTAssertFalse(unknown.affectsLayout)

        let err = #"{"t":"response","id":"r","seq":3,"error":{"code":"not_supported","message":"lands in M3","status":501}}"#
        let r = try XCTUnwrap(KoreControlResponse(json: try XCTUnwrap(JSONSerialization.jsonObject(with: Data(err.utf8)) as? [String: Any])))
        XCTAssertEqual(r.error, KoreControlError(code: "not_supported", message: "lands in M3", status: 501))
        XCTAssertNil(r.payload)
    }

    func testFirstConnectionBootstrapsAndDefersCoveredEvents() {
        var state = KoreControlState()
        XCTAssertNil(state.hello(client: client).reconnectToken)
        let w = state.observe(welcome: welcome())
        XCTAssertEqual(w, .init(bootChanged: false, needsBootstrap: true, replayed: false))
        let request = state.beginBootstrap()
        XCTAssertEqual(request.method, "session.bootstrap")
        XCTAssertEqual(String(decoding: request.payload!, as: UTF8.self), #"{"event_scope":"session"}"#)
        // An event the bootstrap covers is held; a client event is not.
        XCTAssertEqual(state.receive(event(1)), .deferred)
        XCTAssertEqual(state.receive(KoreControlEvent(seq: 2, type: "client_changed")), .apply)
        XCTAssertEqual(state.receive(event(3)), .deferred)
        XCTAssertEqual(state.receive(event(3)), .stale)
        // The response's seq is 1: event 1 is in the snapshot, event 3 is not.
        let outcome = state.receive(bootstrapResponse(request.id, seq: 1, sessions: ["session:1", "session:2"]))
        XCTAssertEqual(outcome, .bootstrapped(released: [event(3)]))
        XCTAssertEqual(state.sessions.map(\.sessionID), ["session:1", "session:2"])
        XCTAssertFalse(state.bootstrapOwed)
        XCTAssertEqual(state.receive(event(4)), .apply)
        XCTAssertNil(state.receive(KoreControlResponse(id: "other", seq: 4)), "not the bootstrap")
    }

    func testResumeSendsTokenAndLastSeqAndReplayContinues() {
        var state = KoreControlState()
        _ = state.observe(welcome: welcome(token: "tok-1"))
        let request = state.beginBootstrap()
        _ = state.receive(bootstrapResponse(request.id, seq: 0, sessions: ["session:1"]))
        for seq in 1...5 { XCTAssertEqual(state.receive(event(UInt64(seq))), .apply) }

        let hello = state.hello(client: client)
        XCTAssertEqual(hello.reconnectToken, "tok-1")
        XCTAssertEqual(hello.lastSeq, 5)
        let w = state.observe(welcome: welcome(token: "tok-2", resumed: true, replayed: true, nextSeq: 6))
        XCTAssertEqual(w, .init(bootChanged: false, needsBootstrap: false, replayed: true))
        XCTAssertEqual(state.receive(event(6)), .apply, "seq continues")
        XCTAssertEqual(state.hello(client: client).reconnectToken, "tok-2", "the token rotates")
    }

    func testReplayedFalseRestartsSeqAndNeedsABootstrap() {
        var state = KoreControlState()
        _ = state.observe(welcome: welcome())
        _ = state.receive(bootstrapResponse(state.beginBootstrap().id, seq: 0, sessions: ["session:1"]))
        _ = state.receive(event(1))
        let w = state.observe(welcome: welcome(token: "tok-2", resumed: true, replayed: false))
        XCTAssertEqual(w, .init(bootChanged: false, needsBootstrap: true, replayed: false))
        XCTAssertEqual(state.lastSeq, 0)
        XCTAssertEqual(state.receive(event(1)), .deferred, "seq restarts at 1, held for the new bootstrap")
    }

    func testABootstrapLostWithTheConnectionIsSentAgainAfterAReplay() {
        var state = KoreControlState()
        _ = state.observe(welcome: welcome())
        _ = state.beginBootstrap()
        XCTAssertEqual(state.receive(event(1)), .deferred)
        let w = state.observe(welcome: welcome(token: "tok-2", resumed: true, replayed: true, nextSeq: 2))
        XCTAssertTrue(w.replayed)
        XCTAssertTrue(w.needsBootstrap, "responses aren't replayed")
        let request = state.beginBootstrap()
        XCTAssertEqual(state.receive(bootstrapResponse(request.id, seq: 1, sessions: ["session:1"])), .bootstrapped(released: []))
    }

    func testBootIDChangeIsNeverAReplay() {
        var state = KoreControlState()
        _ = state.observe(welcome: welcome(boot: "boot_1"))
        _ = state.receive(bootstrapResponse(state.beginBootstrap().id, seq: 0, sessions: ["session:1"]))
        let w = state.observe(welcome: welcome(boot: "boot_2", resumed: true, replayed: true, nextSeq: 1))
        XCTAssertEqual(w, .init(bootChanged: true, needsBootstrap: true, replayed: false))
        XCTAssertEqual(state.sessions, [])
    }

    func testAGapDropsLastSeqFromTheNextHello() {
        var state = KoreControlState()
        _ = state.observe(welcome: welcome())
        _ = state.receive(bootstrapResponse(state.beginBootstrap().id, seq: 0, sessions: []))
        XCTAssertEqual(state.receive(event(1)), .apply)
        XCTAssertEqual(state.receive(event(3)), .gap(expected: 2, got: 3))
        let hello = state.hello(client: client)
        XCTAssertEqual(hello.reconnectToken, "tok-1", "the client is kept")
        XCTAssertNil(hello.lastSeq, "but the stream starts over")
    }

    func testFailedBootstrapReleasesHeldEvents() {
        var state = KoreControlState()
        _ = state.observe(welcome: welcome())
        let request = state.beginBootstrap()
        XCTAssertEqual(state.receive(event(1)), .deferred)
        let error = KoreControlError(code: "internal", message: "x")
        XCTAssertEqual(state.receive(KoreControlResponse(id: request.id, seq: 1, error: error)),
                       .bootstrapFailed(error, released: [event(1)]))
    }

    func testSessionEventsKeepTheListCurrent() throws {
        var state = KoreControlState()
        _ = state.observe(welcome: welcome())
        _ = state.receive(bootstrapResponse(state.beginBootstrap().id, seq: 0, sessions: ["a", "b"]))
        func frame(_ text: String) throws -> KoreControlEvent {
            try XCTUnwrap(KoreControlEvent(json: try XCTUnwrap(JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any])))
        }
        XCTAssertEqual(state.receive(try frame(#"{"t":"event","seq":1,"payload":{"type":"session_created","payload":{"session":{"session_id":"c","label":"C"}}}}"#)), .apply)
        XCTAssertEqual(state.receive(try frame(#"{"t":"event","seq":2,"payload":{"type":"session_moved","payload":{"session_id":"c","before_session_id":"a"}}}"#)), .apply)
        XCTAssertEqual(state.receive(try frame(#"{"t":"event","seq":3,"payload":{"type":"session_destroyed","payload":{"session_id":"b"}}}"#)), .apply)
        XCTAssertEqual(state.receive(try frame(#"{"t":"event","seq":4,"payload":{"type":"session_event","payload":{"session_id":"a","event":{"type":"session_label_changed","payload":{"label":"A2"}}}}}"#)), .apply)
        XCTAssertEqual(state.sessions, [KoreSessionSummary(sessionID: "c", label: "C"), KoreSessionSummary(sessionID: "a", label: "A2")])
    }

    func testInstanceIDValidation() {
        XCTAssertTrue(KoreControl.isValidInstanceID("mac-0123456789ab"))
        XCTAssertTrue(KoreControl.isValidInstanceID(String(repeating: "a", count: 64)))
        XCTAssertFalse(KoreControl.isValidInstanceID(String(repeating: "a", count: 65)))
        XCTAssertFalse(KoreControl.isValidInstanceID(""))
        XCTAssertFalse(KoreControl.isValidInstanceID("a\u{7}b"))
    }
}
