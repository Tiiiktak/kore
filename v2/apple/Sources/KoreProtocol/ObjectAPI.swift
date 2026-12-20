import Foundation

// The v2.1 object-model methods over REST (PROTOCOL_V2.md "Object model
// and event stream"): every method is `POST /api/v2/call/<method>` with
// its payload as the body, answered with its result or
// `{"error":{code,message,status}}`.

extension KoreJSONValue: ExpressibleByStringLiteral, ExpressibleByBooleanLiteral, ExpressibleByFloatLiteral,
                         ExpressibleByIntegerLiteral, ExpressibleByArrayLiteral, ExpressibleByDictionaryLiteral,
                         ExpressibleByNilLiteral {
    public init(stringLiteral value: String) { self = .string(value) }
    public init(booleanLiteral value: Bool) { self = .bool(value) }
    public init(floatLiteral value: Double) { self = .number(value) }
    public init(integerLiteral value: Int) { self = .number(Double(value)) }
    public init(arrayLiteral elements: KoreJSONValue...) { self = .array(elements) }
    public init(dictionaryLiteral elements: (String, KoreJSONValue)...) {
        self = .object(Dictionary(elements, uniquingKeysWith: { _, last in last }))
    }
    public init(nilLiteral: ()) { self = .null }
}

/// A layout of new blocks, as `session.new_window`, `session.new_split`,
/// `session.new_layer` and `session.create` take it (`LayoutSpec`).
public indirect enum KoreLayoutSpec: Equatable, Sendable {
    case block(flavor: String = KoreLayoutSpec.shellFlavor, label: String? = nil)
    case split(direction: KoreSplitDirection, before: KoreLayoutSpec, after: KoreLayoutSpec, ratio: Double? = nil)

    public static let shellFlavor = "kore.terminal.shell"
    /// One new shell block.
    public static let shell = KoreLayoutSpec.block()

    public var json: KoreJSONValue {
        switch self {
        case let .block(flavor, label):
            var block: [String: KoreJSONValue] = ["flavor": .string(flavor)]
            if let label { block["label"] = .string(label) }
            return ["block": .object(block)]
        case let .split(direction, before, after, ratio):
            var split: [String: KoreJSONValue] = ["direction": .string(direction.rawValue), "before": before.json, "after": after.json]
            if let ratio { split["ratio"] = .number(ratio) }
            return ["split": .object(split)]
        }
    }
}

/// Which side of the anchor a new split or a moved block goes on.
public enum KoreSplitSide: String, Codable, Sendable { case before, after }

/// The v2.1 object-model client over REST.
public struct KoreObjectAPI: Sendable {
    public let http: KoreHTTPClient

    public init(http: KoreHTTPClient) { self.http = http }

    /// Calls `method` with `payload` and returns the raw result.
    @discardableResult
    public func call(_ method: String, _ payload: [String: KoreJSONValue] = [:]) async throws -> Data {
        let body = try JSONEncoder().encode(KoreJSONValue.object(payload))
        return try await http.send(path: "/api/v2/call/\(method)", method: "POST", body: body)
    }

    public func call<T: Decodable>(_ method: String, _ payload: [String: KoreJSONValue] = [:], as type: T.Type) async throws -> T {
        try JSONDecoder().decode(T.self, from: try await call(method, payload))
    }

    public func sessions() async throws -> [KoreSessionSummary] {
        try await call("session.list", as: KoreSessionListResponse.self).sessions
    }

    public func view(session id: String) async throws -> KoreSessionView {
        try await call("session.view", ["session_id": .string(id)], as: KoreSessionView.self)
    }

    public func blocks(session id: String) async throws -> [KoreBlockListing] {
        try await call("session.list_blocks", ["session_id": .string(id)], as: KoreListBlocksResponse.self).blocks
    }

    /// `session.create` with one initial window; returns the new session's ID.
    public func createSession(label: String? = nil, layout: KoreLayoutSpec = .shell) async throws -> String {
        var payload: [String: KoreJSONValue] = ["initial_windows": [["layout": layout.json]]]
        if let label { payload["label"] = .string(label) }
        return try await call("session.create", payload, as: Created.self).sessionID ?? ""
    }

    public func newWindow(session: String, layout: KoreLayoutSpec = .shell, label: String? = nil) async throws {
        var payload: [String: KoreJSONValue] = ["session_id": .string(session), "layout": layout.json]
        if let label { payload["window_label"] = .string(label) }
        try await call("session.new_window", payload)
    }

    /// `session.new_split` beside `anchor` (a block or split ID); returns
    /// the first new block.
    @discardableResult
    public func newSplit(session: String, anchor: String, direction: KoreSplitDirection, side: KoreSplitSide = .after,
                         layout: KoreLayoutSpec = .shell) async throws -> String? {
        try await call("session.new_split", ["session_id": .string(session), "anchor_id": .string(anchor),
                                             "direction": .string(direction.rawValue), "side": .string(side.rawValue),
                                             "layout": layout.json], as: Created.self).blockIDs?.first
    }

    public func closeBlock(session: String, block: String) async throws {
        try await call("block.close", ["session_id": .string(session), "block_id": .string(block)])
    }

    public func closeWindow(session: String, window: String) async throws {
        try await call("session.close_window", ["session_id": .string(session), "window_id": .string(window)])
    }

    /// `session.move_window`: before `before`, or last when nil.
    public func moveWindow(session: String, window: String, before: String?) async throws {
        var payload: [String: KoreJSONValue] = ["session_id": .string(session), "window_id": .string(window)]
        if let before { payload["before_window_id"] = .string(before) }
        try await call("session.move_window", payload)
    }

    /// `session.transfer_window` to the end of `target`'s windows.
    public func transferWindow(session: String, window: String, to target: String) async throws {
        try await call("session.transfer_window", ["session_id": .string(session), "window_id": .string(window),
                                                   "to_session_id": .string(target), "focus": .bool(true)])
    }

    /// `session.move`: before `before`, or last when nil.
    public func moveSession(_ session: String, before: String?) async throws {
        var payload: [String: KoreJSONValue] = ["session_id": .string(session)]
        if let before { payload["before_session_id"] = .string(before) }
        try await call("session.move", payload)
    }

    public func destroySession(_ session: String) async throws {
        try await call("session.destroy", ["session_id": .string(session)])
    }

    /// `session.zoom_block`; `zoom: nil` toggles.
    public func zoom(session: String, block: String, zoom: Bool? = nil) async throws {
        var payload: [String: KoreJSONValue] = ["session_id": .string(session), "block_id": .string(block)]
        if let zoom { payload["zoom"] = .bool(zoom) }
        try await call("session.zoom_block", payload)
    }

    public func focus(session: String, block: String) async throws {
        try await call("session.focus_block", ["session_id": .string(session), "block_id": .string(block)])
    }

    public func focus(session: String, window: String) async throws {
        try await call("session.focus_window", ["session_id": .string(session), "window_id": .string(window)])
    }

    /// `session.move_block`: puts `block` on `side` of `anchor` in a split of `direction`.
    public func moveBlock(session: String, block: String, anchor: String, direction: KoreSplitDirection, side: KoreSplitSide) async throws {
        try await call("session.move_block", ["session_id": .string(session), "block_id": .string(block),
                                              "anchor_block_id": .string(anchor), "direction": .string(direction.rawValue),
                                              "side": .string(side.rawValue)])
    }

    /// `session.resize_pane`: the innermost `direction` split with
    /// `before` on its before side and `after` on its after side.
    public func resizePane(session: String, direction: KoreSplitDirection, before: String, after: String, ratio: Double) async throws {
        try await call("session.resize_pane", ["session_id": .string(session), "direction": .string(direction.rawValue),
                                               "before_block_id": .string(before), "after_block_id": .string(after),
                                               "ratio": .number(ratio)])
    }

    public func floatBlock(session: String, block: String, bounds: KoreRect) async throws {
        try await call("session.float_block", ["session_id": .string(session), "block_id": .string(block),
                                               "bounds": [.number(bounds.x), .number(bounds.y), .number(bounds.w), .number(bounds.h)]])
    }

    public func raiseLayer(session: String, layer: String) async throws {
        try await call("session.raise_layer", ["session_id": .string(session), "layer_id": .string(layer)])
    }

    public func setLayerState(session: String, layer: String, state: KoreLayerState, focus: Bool = false) async throws {
        try await call("session.set_layer_state", ["session_id": .string(session), "layer_id": .string(layer),
                                                   "state": .string(state.rawValue), "focus": .bool(focus)])
    }

    public func setLabel(session: String, label: String) async throws {
        try await call("session.set_label", ["session_id": .string(session), "label": .string(label)])
    }

    public func setLabel(session: String, window: String, label: String) async throws {
        try await call("session.set_window_label", ["session_id": .string(session), "window_id": .string(window), "label": .string(label)])
    }

    public func setLabel(session: String, block: String, label: String) async throws {
        try await call("session.set_block_label", ["session_id": .string(session), "block_id": .string(block), "label": .string(label)])
    }

    /// The IDs a creating method answers with; any may be absent.
    private struct Created: Decodable {
        var sessionID: String?
        var blockIDs: [String]?
        enum CodingKeys: String, CodingKey { case sessionID = "session_id", blockIDs = "block_ids", session }
        struct Session: Decodable { var sessionID: String; enum CodingKeys: String, CodingKey { case sessionID = "session_id" } }
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            sessionID = try c.decodeIfPresent(String.self, forKey: .sessionID)
                ?? c.decodeIfPresent(Session.self, forKey: .session)?.sessionID
            blockIDs = try c.decodeIfPresent([String].self, forKey: .blockIDs)
        }
    }
}
