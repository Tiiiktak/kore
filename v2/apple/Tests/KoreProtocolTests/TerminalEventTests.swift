import XCTest
@testable import KoreProtocol

final class TerminalEventTests: XCTestCase {
    func testDecodesAllMetadataEventSchemas() throws {
        let program = #"{"type":"program_status","block_id":"b1","at":9,"record":{"id":"build/test","state":"blocked","kind":"permission","progress":40,"app":"cargo","title":"Tests","message":"Running","updated_at":7}}"#
        let semantic = #"{"type":"semantic_prompt","kind":"command_end","prompt_kind":"primary","has_exit_code":true,"exit_code":7,"command":"cargo test","error":""}"#
        let notification = #"{"type":"notification","source":"osc777","title":"Build","body":"Done"}"#
        let progress = #"{"type":"progress","state":"set","progress":64}"#

        guard case let .metadata(.programStatus(record)) = try KoreTerminalEvent(decoding: Data(program.utf8)) else {
            return XCTFail("program status not decoded")
        }
        XCTAssertEqual(record.id, "build/test")
        XCTAssertEqual(record.kind, "permission")
        XCTAssertEqual(record.progress, 40)
        XCTAssertEqual(record.updatedAt, 7)

        guard case let .metadata(.semanticPrompt(event)) = try KoreTerminalEvent(decoding: Data(semantic.utf8)) else {
            return XCTFail("semantic prompt not decoded")
        }
        XCTAssertEqual(event.kind, .commandEnd)
        XCTAssertEqual(event.exitCode, 7)

        guard case let .metadata(.notification(notificationEvent)) = try KoreTerminalEvent(decoding: Data(notification.utf8)) else {
            return XCTFail("notification not decoded")
        }
        XCTAssertEqual(notificationEvent.source, "osc777")

        guard case let .metadata(.progress(progressEvent)) = try KoreTerminalEvent(decoding: Data(progress.utf8)) else {
            return XCTFail("progress not decoded")
        }
        XCTAssertEqual(progressEvent.state, .set)
        XCTAssertEqual(progressEvent.progress, 64)
    }

    func testSemanticPromptEncodesSnakeCaseAndRoundTrips() throws {
        let event = KoreTerminalMetadataEvent.semanticPrompt(KoreSemanticPromptEvent(
            kind: .commandEnd, promptKind: .continuation, hasExitCode: true, exitCode: 3, command: "make", error: ""))
        let data = try JSONEncoder().encode(event)
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(json["prompt_kind"] as? String, "continuation")
        XCTAssertEqual(json["has_exit_code"] as? Bool, true)
        XCTAssertEqual(json["exit_code"] as? Int, 3)
        XCTAssertNil(json["promptKind"])
        XCTAssertEqual(try JSONDecoder().decode(KoreTerminalMetadataEvent.self, from: data), event)
    }

    func testProgramStatusProjectionClearsDescendantsAndComputesPriority() {
        var state = KoreProgramStatusState()
        state.apply(KoreProgramStatusRecord(id: "root", state: "working", updatedAt: 1))
        state.apply(KoreProgramStatusRecord(id: "root/child", state: "blocked", kind: "question", updatedAt: 2))
        XCTAssertEqual(state.activity, "blocked")

        state.apply(KoreProgramStatusRecord(id: "root", state: "clear", updatedAt: 3))
        XCTAssertTrue(state.records.isEmpty)
        XCTAssertEqual(state.activity, "idle")
    }

    func testProgressStateApplyAndClear() {
        var state = KoreTerminalProgressState()
        state.apply(KoreProgressEvent(state: .set, progress: 25))
        XCTAssertEqual(state.state, .set)
        XCTAssertEqual(state.progress, 25)
        XCTAssertNotNil(state.updatedAt)

        state.apply(KoreProgressEvent(state: .remove, progress: -1))
        XCTAssertEqual(state.state, .remove)
        XCTAssertNil(state.updatedAt)
    }
}
