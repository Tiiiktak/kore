import Foundation

// Kore v2.1 object-model views (`session.view`, `session.list`,
// `session.list_blocks`, `session.describe_block`).
//
// These mirror `kore_proto::object_model` (v2/crates/kore-proto/src/object_model.rs)
// field for field, including its serde leniency, so a Swift client reads the
// same JSON the Rust types read and writes the same JSON they write:
// - Unknown fields are accepted and dropped, as Rust drops them.
// - A field Rust marks `#[serde(default)]` may be missing, but an explicit
//   `null` for a non-optional field is a decoding error, as in serde.
// - Arrays Rex types as `null | array` decode `null` as empty (`null_default`).
// - Optional fields are left out when nil; `creator_name`, `flavor`, and
//   `host_id` are left out when empty; `label` is always written.
// - Enums that Rex documents as "treat a value you don't know as X" decode
//   any other string as X; a non-string is still an error.
//
// IDs are plain strings. Like the Rust types, decoding does not validate them.

// MARK: - Geometry

/// `[x, y, w, h]` as fractions of the window's width and height
/// (rex-api/session.view.txt). Encoded as a four-number array; any other
/// length is a decoding error, as for Rust's `[f64; 4]`.
public struct KoreRect: Codable, Hashable, Sendable {
    public var x: Double, y: Double, w: Double, h: Double

    /// The whole window, `[0, 0, 1, 1]` (Rust `FULL_RECT`).
    public static let full = KoreRect(x: 0, y: 0, w: 1, h: 1)

    public init(x: Double, y: Double, w: Double, h: Double) {
        self.x = x; self.y = y; self.w = w; self.h = h
    }

    public var maxX: Double { x + w }
    public var maxY: Double { y + h }
    public var midX: Double { x + w / 2 }
    public var midY: Double { y + h / 2 }

    /// Divides the rect between a split's `before` and `after` sides with the
    /// same arithmetic as Rust `split_rect`, so derived rects match the
    /// daemon's bit for bit.
    public func split(_ direction: KoreSplitDirection, ratio: Double) -> (before: KoreRect, after: KoreRect) {
        switch direction {
        case .horizontal:
            return (KoreRect(x: x, y: y, w: w * ratio, h: h), KoreRect(x: x + w * ratio, y: y, w: w * (1.0 - ratio), h: h))
        case .vertical:
            return (KoreRect(x: x, y: y, w: w, h: h * ratio), KoreRect(x: x, y: y + h * ratio, w: w, h: h * (1.0 - ratio)))
        }
    }

    public init(from decoder: Decoder) throws {
        let values = try decoder.singleValueContainer().decode([Double].self)
        guard values.count == 4 else {
            throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "invalid length \(values.count), expected an array of length 4"))
        }
        self.init(x: values[0], y: values[1], w: values[2], h: values[3])
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        try c.encode([x, y, w, h])
    }
}

/// A split ratio is valid when it is finite and strictly between 0 and 1 (Rust `ratio_is_valid`).
public func koreRatioIsValid(_ ratio: Double) -> Bool {
    ratio.isFinite && ratio > 0 && ratio < 1
}

// MARK: - Enums

/// `horizontal` puts `before` left of `after`; `vertical` puts it above.
/// Decoding this type on its own is strict. Inside a split, `direction` is
/// lenient ("Draw a direction you don't know as 'horizontal'",
/// rex-api/session.view.txt; Rust `lenient_direction`).
public enum KoreSplitDirection: String, Codable, CaseIterable, Sendable {
    case horizontal, vertical
}

/// "Draw a kind you don't know as 'floating'" (rex-api/session.view.txt; Rust `#[serde(other)]`).
public enum KoreLayerKind: String, Codable, CaseIterable, Sendable {
    case tiled, floating
    public init(from decoder: Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .floating
    }
}

/// Request-side layer state: unknown values are an error
/// (rex-api/session.set_layer_state.txt). Inside a layer view, `state` is
/// lenient ("Draw a state you don't know as normal"; Rust `lenient_layer_state`).
public enum KoreLayerState: String, Codable, CaseIterable, Sendable {
    case normal, minimized
}

/// "Treat a value you don't know as 'detached'" (rex-api/session.list_blocks.txt; Rust `#[serde(other)]`).
public enum KorePlacement: String, Codable, CaseIterable, Sendable {
    case placed, detached
    public init(from decoder: Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .detached
    }
}

/// `session.focus_direction` directions (rex-api/session.focus_direction.txt). Strict.
public enum KoreFocusDirection: String, Codable, CaseIterable, Sendable {
    case left, right, up, down
}

/// "Treat a kind you don't know as other" (rex-api/session.list_clients.txt; Rust `#[serde(other)]`).
public enum KoreClientKind: String, Codable, CaseIterable, Sendable {
    case app, cli, agent, other
    public init(from decoder: Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .other
    }
}

/// "Treat a platform you don't know as other" (rex-api/session.list_clients.txt; Rust `#[serde(other)]`).
public enum KorePlatform: String, Codable, CaseIterable, Sendable {
    case macos, ios, linux, windows, freebsd, web, other
    public init(from decoder: Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .other
    }
}

/// "Treat a missing or unknown value as connected" (rex-api/session.list_clients.txt;
/// Rust `#[serde(other)]`). A struct holding it decides what "missing" means.
public enum KoreConnectionState: String, Codable, CaseIterable, Sendable {
    case connected, lost
    public init(from decoder: Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .connected
    }
}

// MARK: - session.view

/// The revisioned structural snapshot of one session (rex-api/session.view.txt).
public struct KoreSessionView: Codable, Equatable, Sendable {
    public var revision: UInt64
    public var sessionID: String
    public var label: String
    /// Left out when the session has no windows.
    public var activeWindowID: String?
    /// The session's windows in tab order.
    public var windows: [KoreWindowView]

    public init(revision: UInt64, sessionID: String, label: String = "", activeWindowID: String? = nil, windows: [KoreWindowView] = []) {
        self.revision = revision; self.sessionID = sessionID; self.label = label; self.activeWindowID = activeWindowID; self.windows = windows
    }

    /// The window the session shows, if any.
    public var activeWindow: KoreWindowView? {
        guard let id = activeWindowID else { return nil }
        return windows.first { $0.windowID == id }
    }

    /// Whether a `session_view_changed` event with `revision` means this view
    /// is stale. Events can arrive out of revision order, so re-fetch
    /// `session.view` only for a higher revision (rex-api/session.view.txt).
    public func isStale(comparedTo revision: UInt64) -> Bool { revision > self.revision }

    enum CodingKeys: String, CodingKey { case revision, sessionID = "session_id", label, activeWindowID = "active_window_id", windows }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        revision = try c.decode(UInt64.self, forKey: .revision)
        sessionID = try c.decode(String.self, forKey: .sessionID)
        label = try c.koreDefaulted(String.self, forKey: .label, default: "")
        activeWindowID = try c.decodeIfPresent(String.self, forKey: .activeWindowID)
        windows = try c.decodeIfPresent([KoreWindowView].self, forKey: .windows) ?? []
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(revision, forKey: .revision)
        try c.encode(sessionID, forKey: .sessionID)
        try c.encode(label, forKey: .label)
        try c.encodeIfPresent(activeWindowID, forKey: .activeWindowID)
        try c.encode(windows, forKey: .windows)
    }
}

/// A window (a tab): the tiled layer first, then floating layers back to front.
public struct KoreWindowView: Codable, Equatable, Sendable {
    public var windowID: String
    public var label: String
    /// The block that receives typing while the window is active.
    public var focusedBlockID: String?
    /// Back to front; the first is the tiled layer.
    public var layers: [KoreLayerView]
    /// The tiled block zoomed to fill the window: drawn over the whole
    /// window, behind the floating layers.
    public var tiledZoomedBlockID: String?
    /// The focused block, if it is zoomed. If it equals `tiledZoomedBlockID`
    /// it is drawn as that field says; otherwise it is a floating block,
    /// drawn over the whole window in front of every layer.
    public var zoomedBlockID: String?

    public init(windowID: String, label: String = "", focusedBlockID: String? = nil, layers: [KoreLayerView] = [], tiledZoomedBlockID: String? = nil, zoomedBlockID: String? = nil) {
        self.windowID = windowID; self.label = label; self.focusedBlockID = focusedBlockID; self.layers = layers
        self.tiledZoomedBlockID = tiledZoomedBlockID; self.zoomedBlockID = zoomedBlockID
    }

    /// Every block of the window in layout order: the tiled layout, then
    /// floating layers back to front (Rust `WindowEntity::block_ids`).
    public var blockIDs: [String] { layers.flatMap { $0.layout?.blockIDs ?? [] } }

    /// The layer holding a block.
    public func layer(containing blockID: String) -> KoreLayerView? {
        layers.first { $0.layout?.contains(blockID) == true }
    }

    enum CodingKeys: String, CodingKey { case windowID = "window_id", label, focusedBlockID = "focused_block_id", layers, tiledZoomedBlockID = "tiled_zoomed_block_id", zoomedBlockID = "zoomed_block_id" }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        windowID = try c.decode(String.self, forKey: .windowID)
        label = try c.koreDefaulted(String.self, forKey: .label, default: "")
        focusedBlockID = try c.decodeIfPresent(String.self, forKey: .focusedBlockID)
        layers = try c.decodeIfPresent([KoreLayerView].self, forKey: .layers) ?? []
        tiledZoomedBlockID = try c.decodeIfPresent(String.self, forKey: .tiledZoomedBlockID)
        zoomedBlockID = try c.decodeIfPresent(String.self, forKey: .zoomedBlockID)
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(windowID, forKey: .windowID)
        try c.encode(label, forKey: .label)
        try c.encodeIfPresent(focusedBlockID, forKey: .focusedBlockID)
        try c.encode(layers, forKey: .layers)
        try c.encodeIfPresent(tiledZoomedBlockID, forKey: .tiledZoomedBlockID)
        try c.encodeIfPresent(zoomedBlockID, forKey: .zoomedBlockID)
    }
}

/// A layer: the window's tiled layout or a floating layer.
public struct KoreLayerView: Codable, Equatable, Sendable {
    public var layerID: String
    public var kind: KoreLayerKind
    /// Where the layer sits, as window fractions. `[0, 0, 1, 1]` for the tiled layer.
    public var bounds: KoreRect
    /// `nil` (encoded as `null`) when the layer is empty.
    public var layout: KoreViewLayoutNode?
    /// The layer's blocks in layout order.
    public var blocks: [KoreBlockView]
    /// `nil` for a normal layer. Only `minimized` is kept: "Draw a state you
    /// don't know as normal" (rex-api/session.view.txt; Rust `lenient_layer_state`).
    public var state: KoreLayerState?

    public init(layerID: String, kind: KoreLayerKind, bounds: KoreRect = .full, layout: KoreViewLayoutNode? = nil, blocks: [KoreBlockView] = [], state: KoreLayerState? = nil) {
        self.layerID = layerID; self.kind = kind; self.bounds = bounds; self.layout = layout; self.blocks = blocks
        self.state = state == .minimized ? .minimized : nil
    }

    /// "'minimized' means don't draw it, though its blocks keep running" (rex-api/session.view.txt).
    public var isMinimized: Bool { state == .minimized }

    enum CodingKeys: String, CodingKey { case layerID = "layer_id", kind, bounds, layout, blocks, state }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        layerID = try c.decode(String.self, forKey: .layerID)
        kind = try c.decode(KoreLayerKind.self, forKey: .kind)
        bounds = try c.decode(KoreRect.self, forKey: .bounds)
        layout = try c.decodeIfPresent(KoreViewLayoutNode.self, forKey: .layout)
        blocks = try c.decodeIfPresent([KoreBlockView].self, forKey: .blocks) ?? []
        state = try c.decodeIfPresent(String.self, forKey: .state) == KoreLayerState.minimized.rawValue ? .minimized : nil
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(layerID, forKey: .layerID)
        try c.encode(kind, forKey: .kind)
        try c.encode(bounds, forKey: .bounds)
        if let layout { try c.encode(layout, forKey: .layout) } else { try c.encodeNil(forKey: .layout) }
        try c.encode(blocks, forKey: .blocks)
        if state == .minimized { try c.encode(KoreLayerState.minimized, forKey: .state) }
    }
}

/// A layout node with its rect. Exactly one of `blockID` and `split` is set
/// by a well-behaved server; like Rust, decoding doesn't enforce it.
public struct KoreViewLayoutNode: Codable, Equatable, Sendable {
    /// Where the node sits, as fractions of the window (not of the layer).
    public var rect: KoreRect
    public var blockID: String?
    public var split: KoreViewSplit? {
        get { splitBox?.value }
        set { splitBox = newValue.map(KoreBox.init) }
    }
    private var splitBox: KoreBox<KoreViewSplit>?

    public init(rect: KoreRect, blockID: String) {
        self.rect = rect; self.blockID = blockID; self.splitBox = nil
    }
    public init(rect: KoreRect, split: KoreViewSplit) {
        self.rect = rect; self.blockID = nil; self.splitBox = KoreBox(split)
    }
    public init(rect: KoreRect, blockID: String?, split: KoreViewSplit?) {
        self.rect = rect; self.blockID = blockID; self.splitBox = split.map(KoreBox.init)
    }

    /// Block IDs in layout order: each split's `before` ahead of its `after`.
    public var blockIDs: [String] {
        var out: [String] = []
        func walk(_ n: KoreViewLayoutNode) {
            if let b = n.blockID { out.append(b) }
            if let s = n.split { walk(s.before); walk(s.after) }
        }
        walk(self)
        return out
    }

    public func contains(_ blockID: String) -> Bool { blockIDs.contains(blockID) }

    enum CodingKeys: String, CodingKey { case rect, blockID = "block_id", split }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        rect = try c.decode(KoreRect.self, forKey: .rect)
        blockID = try c.decodeIfPresent(String.self, forKey: .blockID)
        splitBox = try c.decodeIfPresent(KoreViewSplit.self, forKey: .split).map(KoreBox.init)
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(rect, forKey: .rect)
        try c.encodeIfPresent(blockID, forKey: .blockID)
        try c.encodeIfPresent(split, forKey: .split)
    }
}

/// How a layout node divides in two.
public struct KoreViewSplit: Codable, Equatable, Sendable {
    /// Stable while the split exists, so splits can be matched across views.
    public var splitID: String
    public var direction: KoreSplitDirection
    /// The fraction of the space `before` gets.
    public var ratio: Double
    /// Left or top.
    public var before: KoreViewLayoutNode
    /// Right or bottom.
    public var after: KoreViewLayoutNode

    public init(splitID: String, direction: KoreSplitDirection, ratio: Double, before: KoreViewLayoutNode, after: KoreViewLayoutNode) {
        self.splitID = splitID; self.direction = direction; self.ratio = ratio; self.before = before; self.after = after
    }

    enum CodingKeys: String, CodingKey { case splitID = "split_id", direction, ratio, before, after }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        splitID = try c.decode(String.self, forKey: .splitID)
        // Rust `lenient_direction`: the field is required, `null` or any
        // string but "vertical" is horizontal, a non-string is an error.
        guard c.contains(.direction) else {
            throw DecodingError.keyNotFound(CodingKeys.direction, .init(codingPath: c.codingPath, debugDescription: "missing field `direction`"))
        }
        direction = try c.decodeIfPresent(String.self, forKey: .direction) == KoreSplitDirection.vertical.rawValue ? .vertical : .horizontal
        ratio = try c.decode(Double.self, forKey: .ratio)
        before = try c.decode(KoreViewLayoutNode.self, forKey: .before)
        after = try c.decode(KoreViewLayoutNode.self, forKey: .after)
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(splitID, forKey: .splitID)
        try c.encode(direction, forKey: .direction)
        try c.encode(ratio, forKey: .ratio)
        try c.encode(before, forKey: .before)
        try c.encode(after, forKey: .after)
    }
}

/// Polymorphic panel flavor inside a Tab's split tree or floating layer.
/// Maps 1:1 to `BlockView.flavor` (`"terminal"`, `"file"`, `"browser"`, extensible).
public enum KorePanelKind: Equatable, Hashable, Sendable {
    case terminal
    case file
    case browser
    case custom(String)

    public init(flavor raw: String) {
        let lower = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if lower.isEmpty || lower == "terminal" || lower == "shell" || lower.contains("terminal") {
            self = .terminal
        } else if lower == "file" || lower == "files" || lower == "kore.panel.file" || lower.contains(".file") {
            self = .file
        } else if lower == "browser" || lower == "web" || lower == "kore.panel.browser" || lower.contains(".browser") {
            self = .browser
        } else {
            self = .custom(raw)
        }
    }

    public var flavorString: String {
        switch self {
        case .terminal: return "kore.terminal.shell"
        case .file: return "file"
        case .browser: return "browser"
        case .custom(let raw): return raw
        }
    }
}

/// A block as `session.view` shows it.
public struct KoreBlockView: Codable, Equatable, Sendable {
    public var blockID: String
    public var label: String
    /// Left out when empty.
    public var creatorName: String
    /// Left out when empty.
    public var flavor: String
    /// Left out when empty. Equal to the local server's `host_id` when the
    /// block sees the same files; otherwise treat it as remote.
    public var hostID: String
    /// The owning client; left out when the block has no owner.
    public var owner: String?
    /// Kore-only: `false` while the block's federated node is unreachable.
    /// Left out when the node is reachable.
    public var reachable: Bool?
    /// Kore-only: the node running the block, left out when it is the
    /// daemon serving the view.
    public var nodeID: String?
    /// Optional polymorphic panel configuration (e.g. `{"path": "..."}` for `file`,
    /// `{"url": "..."}` for `browser`). Omitted when nil for backward compatibility.
    public var panelConfig: [String: KoreJSONValue]?

    public init(blockID: String, label: String = "", creatorName: String = "", flavor: String = "", hostID: String = "", owner: String? = nil, reachable: Bool? = nil, nodeID: String? = nil, panelConfig: [String: KoreJSONValue]? = nil) {
        self.blockID = blockID; self.label = label; self.creatorName = creatorName; self.flavor = flavor; self.hostID = hostID
        self.owner = owner; self.reachable = reachable; self.nodeID = nodeID; self.panelConfig = panelConfig
    }

    /// Only an explicit `false` means unreachable.
    public var isReachable: Bool { reachable != false }

    /// Canonical polymorphic panel kind derived from `flavor`.
    public var panelKind: KorePanelKind { KorePanelKind(flavor: flavor) }

    enum CodingKeys: String, CodingKey {
        case blockID = "block_id", label, creatorName = "creator_name", flavor, hostID = "host_id"
        case owner, reachable, nodeID = "node_id", panelConfig = "panel_config"
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        blockID = try c.decode(String.self, forKey: .blockID)
        label = try c.koreDefaulted(String.self, forKey: .label, default: "")
        creatorName = try c.koreDefaulted(String.self, forKey: .creatorName, default: "")
        flavor = try c.koreDefaulted(String.self, forKey: .flavor, default: "")
        hostID = try c.koreDefaulted(String.self, forKey: .hostID, default: "")
        owner = try c.decodeIfPresent(String.self, forKey: .owner)
        reachable = try c.decodeIfPresent(Bool.self, forKey: .reachable)
        nodeID = try c.decodeIfPresent(String.self, forKey: .nodeID)
        panelConfig = try c.decodeIfPresent([String: KoreJSONValue].self, forKey: .panelConfig)
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(blockID, forKey: .blockID)
        try c.encode(label, forKey: .label)
        if !creatorName.isEmpty { try c.encode(creatorName, forKey: .creatorName) }
        if !flavor.isEmpty { try c.encode(flavor, forKey: .flavor) }
        if !hostID.isEmpty { try c.encode(hostID, forKey: .hostID) }
        try c.encodeIfPresent(owner, forKey: .owner)
        try c.encodeIfPresent(reachable, forKey: .reachable)
        try c.encodeIfPresent(nodeID, forKey: .nodeID)
        try c.encodeIfPresent(panelConfig, forKey: .panelConfig)
    }
}

// MARK: - Listings

// `KoreSessionSummary` (`{session_id, label}`) is declared in Control.swift.

/// A block as `session.list_blocks` and `session.describe_block` return it.
public struct KoreBlockListing: Codable, Equatable, Sendable {
    public var blockID: String
    public var label: String
    public var creatorName: String
    public var flavor: String
    public var hostID: String
    /// Unknown values read as `detached` (rex-api/session.list_blocks.txt).
    public var placement: KorePlacement
    /// Left out when the block is detached.
    public var windowID: String?
    public var owner: String?
    /// Kore-only, as in `KoreBlockView.reachable`.
    public var reachable: Bool?
    /// Kore-only, as in `KoreBlockView.nodeID`.
    public var nodeID: String?
    /// Optional polymorphic panel configuration.
    public var panelConfig: [String: KoreJSONValue]?

    public init(blockID: String, label: String, creatorName: String = "", flavor: String = "", hostID: String = "", placement: KorePlacement, windowID: String? = nil, owner: String? = nil, reachable: Bool? = nil, nodeID: String? = nil, panelConfig: [String: KoreJSONValue]? = nil) {
        self.blockID = blockID; self.label = label; self.creatorName = creatorName; self.flavor = flavor; self.hostID = hostID
        self.placement = placement; self.windowID = windowID; self.owner = owner; self.reachable = reachable; self.nodeID = nodeID; self.panelConfig = panelConfig
    }

    public var panelKind: KorePanelKind { KorePanelKind(flavor: flavor) }

    enum CodingKeys: String, CodingKey {
        case blockID = "block_id", label, creatorName = "creator_name", flavor, hostID = "host_id"
        case placement, windowID = "window_id", owner, reachable, nodeID = "node_id", panelConfig = "panel_config"
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        blockID = try c.decode(String.self, forKey: .blockID)
        label = try c.decode(String.self, forKey: .label)
        creatorName = try c.koreDefaulted(String.self, forKey: .creatorName, default: "")
        flavor = try c.koreDefaulted(String.self, forKey: .flavor, default: "")
        hostID = try c.koreDefaulted(String.self, forKey: .hostID, default: "")
        placement = try c.decode(KorePlacement.self, forKey: .placement)
        windowID = try c.decodeIfPresent(String.self, forKey: .windowID)
        owner = try c.decodeIfPresent(String.self, forKey: .owner)
        reachable = try c.decodeIfPresent(Bool.self, forKey: .reachable)
        nodeID = try c.decodeIfPresent(String.self, forKey: .nodeID)
        panelConfig = try c.decodeIfPresent([String: KoreJSONValue].self, forKey: .panelConfig)
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(blockID, forKey: .blockID)
        try c.encode(label, forKey: .label)
        if !creatorName.isEmpty { try c.encode(creatorName, forKey: .creatorName) }
        if !flavor.isEmpty { try c.encode(flavor, forKey: .flavor) }
        if !hostID.isEmpty { try c.encode(hostID, forKey: .hostID) }
        try c.encode(placement, forKey: .placement)
        try c.encodeIfPresent(windowID, forKey: .windowID)
        try c.encodeIfPresent(owner, forKey: .owner)
        try c.encodeIfPresent(reachable, forKey: .reachable)
        try c.encodeIfPresent(nodeID, forKey: .nodeID)
        try c.encodeIfPresent(panelConfig, forKey: .panelConfig)
    }
}

/// `session.list` result. `null` reads as no sessions.
public struct KoreSessionListResponse: Codable, Equatable, Sendable {
    public var sessions: [KoreSessionSummary]
    public init(sessions: [KoreSessionSummary]) { self.sessions = sessions }
    enum CodingKeys: String, CodingKey { case sessions }
    public init(from decoder: Decoder) throws {
        sessions = try decoder.container(keyedBy: CodingKeys.self).decodeIfPresent([KoreSessionSummary].self, forKey: .sessions) ?? []
    }
}

/// `session.list_blocks` result, sorted by `block_id`. `null` reads as no blocks.
public struct KoreListBlocksResponse: Codable, Equatable, Sendable {
    public var blocks: [KoreBlockListing]
    public init(blocks: [KoreBlockListing]) { self.blocks = blocks }
    enum CodingKeys: String, CodingKey { case blocks }
    public init(from decoder: Decoder) throws {
        blocks = try decoder.container(keyedBy: CodingKeys.self).decodeIfPresent([KoreBlockListing].self, forKey: .blocks) ?? []
    }
}

// MARK: - Labels

/// The labels the server gives windows and blocks that have none.
public enum KoreDefaultLabel {
    /// Rust `default_label`: the prefix and the last eight hex digits of
    /// the ID's body ("Window 89abcdef", "Block 89abcdef").
    public static func make(_ prefix: String, _ id: String) -> String {
        let body = id.firstIndex(of: ":").map { id[id.index(after: $0)...] } ?? Substring(id)
        let hex = body.filter(\.isHexDigit).lowercased()
        return "\(prefix) \(hex.suffix(8))"
    }
}

// MARK: - Helpers

/// Immutable heap box that breaks the node/split recursion while keeping value semantics.
private final class KoreBox<Value: Equatable & Sendable>: Equatable, Sendable {
    let value: Value
    init(_ value: Value) { self.value = value }
    static func == (a: KoreBox, b: KoreBox) -> Bool { a === b || a.value == b.value }
}

extension KeyedDecodingContainer {
    /// serde `#[serde(default)]` on a non-optional field: a missing key gives
    /// the default, but an explicit `null` is an error.
    func koreDefaulted<T: Decodable>(_ type: T.Type, forKey key: Key, default value: T) throws -> T {
        contains(key) ? try decode(T.self, forKey: key) : value
    }
}
