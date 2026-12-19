import XCTest
@testable import KoreProtocol

final class ResourcesTests: XCTestCase {
    func testLayoutTreeAndUnknownFields() throws {
        let json = #"{"revision":2,"root":{"type":"split","id":"sp-1","dir":"row","ratio":0.5,"a":{"type":"leaf","block_id":"a"},"b":{"type":"leaf","block_id":"b"},"future":true},"focused_block":"b","zoomed_block":null,"future":42}"#
        let tree = try JSONDecoder().decode(KoreLayoutTree.self, from: Data(json.utf8))
        XCTAssertEqual(tree.focusedBlock, "b")
        guard case let .split(id, direction, ratio, _, b) = tree.root, case let .leaf(blockID) = b else { return XCTFail("split") }
        XCTAssertEqual(id, "sp-1"); XCTAssertEqual(direction, "row"); XCTAssertEqual(ratio, 0.5); XCTAssertEqual(blockID, "b")
    }
    func testRequestEncoding() throws {
        var request = KoreCreateBlock(name: "test"); request.clientRequestID = "r1"; request.size = KoreCreateSize(cols: 80, rows: 24)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(request)) as? [String: Any])
        XCTAssertEqual(object["client_request_id"] as? String, "r1")
        XCTAssertEqual((object["size"] as? [String: Int])?["pixel_w"], 0)
        let split = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(KoreSplitRequest(blockID: "a", newBlockID: "b"))) as? [String: Any])
        XCTAssertEqual(split["block_id"] as? String, "a"); XCTAssertEqual(split["new_block_id"] as? String, "b")
    }
    func testUnknownLayoutNodeAndFieldsRoundTrip() throws {
        let json = #"{"revision":1,"root":{"type":"future","value":7},"future":42}"#
        let tree = try JSONDecoder().decode(KoreLayoutTree.self, from: Data(json.utf8))
        guard case let .unknown(type, fields) = tree.root else { return XCTFail("unknown node") }
        XCTAssertEqual(type, "future"); XCTAssertEqual(fields["value"], .number(7))
        let reencoded = try JSONDecoder().decode(KoreLayoutTree.self, from: JSONEncoder().encode(tree))
        guard case let .unknown(type2, fields2) = reencoded.root else { return XCTFail("unknown node") }
        XCTAssertEqual(type2, "future"); XCTAssertEqual(fields2["value"], .number(7))
    }

    func testUndoCloseEntryDecodingAndRoundTrip() throws {
        let json = #"{"undo_id":"undo_abc","node_ip":"10.0.0.1","name":"kore-demo","entity_id":"block-1","label":"demo","provider":"claude","cwd":"/tmp/demo","closed_at":100,"expires_at":160,"undoable_for_secs":60,"future":"ignored"}"#
        let entry = try JSONDecoder().decode(KoreUndoCloseEntry.self, from: Data(json.utf8))
        XCTAssertEqual(entry.undoID, "undo_abc")
        XCTAssertEqual(entry.entityID, "block-1")
        XCTAssertEqual(entry.undoableForSecs, 60)
        XCTAssertEqual(entry.extensions["future"], .string("ignored"))
        let reencoded = try JSONDecoder().decode(KoreUndoCloseEntry.self, from: JSONEncoder().encode(entry))
        XCTAssertEqual(reencoded, entry)
    }

    func testBlockInputRequestEncoding() throws {
        let request = KoreBlockInputRequest(name: "kore-demo", text: "ls\r")
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(request)) as? [String: Any])
        XCTAssertEqual(object["name"] as? String, "kore-demo")
        XCTAssertEqual(object["text"] as? String, "ls\r")
        XCTAssertNil(object["data_b64"])
    }

    func testBlockDecodingWithAgentBindingAndMissingOptionalFields() throws {
        let json = #"{"id":"block:1","name":"kore-demo","session_id":"session:1","host_id":"host","cwd":"/tmp","title":"demo","status":"running","size":{"cols":80,"rows":24},"seq":7,"created_at":1,"updated_at":2,"agent":{"provider":"claude","session_id":"abc","activity":"working"}}"#
        let block = try JSONDecoder().decode(KoreBlock.self, from: Data(json.utf8))
        XCTAssertEqual(block.id, "block:1")
        XCTAssertEqual(block.agent?.provider, "claude")
        XCTAssertEqual(block.agent?.activity, "working")
        XCTAssertNil(block.pid)
    }

    func testBlockCaptureDecoding() throws {
        let json = #"{"ok":true,"output":"hi\n","text":"hi","lines":1,"cols":80,"rows":24,"cursor_x":2,"cursor_y":1}"#
        let capture = try JSONDecoder().decode(KoreBlockCapture.self, from: Data(json.utf8))
        XCTAssertEqual(capture.output, "hi\n")
        XCTAssertEqual(capture.cursorX, 2)
        XCTAssertEqual(capture.cursorY, 1)
        XCTAssertEqual(capture.cols, 80)
    }

    func testFSListingAndFileContentDecoding() throws {
        let listJSON = #"{"ok":true,"path":"/tmp","entries":[{"name":"a.txt","kind":"file","size":3,"mtime":1,"broken":false},{"name":"dir","kind":"dir","size":0,"mtime":2,"target":"sub","broken":true}],"truncated":false}"#
        let listing = try JSONDecoder().decode(KoreFSListing.self, from: Data(listJSON.utf8))
        XCTAssertEqual(listing.entries.count, 2)
        XCTAssertEqual(listing.entries[1].target, "sub")
        XCTAssertTrue(listing.entries[1].broken)

        let fileJSON = #"{"ok":true,"path":"/tmp/a.txt","content":"abc","size":3,"truncated":false,"binary":false}"#
        let file = try JSONDecoder().decode(KoreFileContent.self, from: Data(fileJSON.utf8))
        XCTAssertEqual(file.content, "abc")
        XCTAssertEqual(file.size, 3)
        XCTAssertFalse(file.truncated)
    }
}
