import Foundation

/// What `KoreObjectModelAdapter` makes from one v2.0 host's data: its
/// `session.view`, and its blocks as `session.list_blocks` would list them.
public struct KoreAdaptedObjectModel: Equatable, Sendable {
    public var view: KoreSessionView
    /// Every block passed in, placed and detached, sorted by `block_id`
    /// (rex-api/session.list_blocks.txt). Placed blocks carry the window ID.
    public var blocks: [KoreBlockListing]
    /// Blocks the tree doesn't place, sorted by ID.
    public var detachedBlockIDs: [String]
}

/// Draws today's v2.0 daemon data through the v2.1 object model, so the app
/// can use `KoreSessionView`, `KoreWindowLayout`, and `KoreFocusNavigation`
/// before the v2.1 daemon lands.
///
/// Mapping. A v2.0 daemon has one layout tree per host
/// (`/api/v2/layout/tree`), and that tree holds blocks of many v2.0
/// sessions: each block has its own `session_id`. So the v2.0 session is not
/// a v2.1 session, and the adapter never groups by it. Splitting the tree by
/// session would show each pane alone and lose every split. Instead:
/// - The whole host tree becomes one synthetic `KoreSessionView` with one
///   window and one tiled layer holding every block the tree places,
///   whatever its v2.0 session. The session ID and label are the caller's
///   (the host's ID and label, see `adapt(blocks:tree:host:)`).
/// - Blocks the tree doesn't place are detached: in `blocks` and
///   `detachedBlockIDs`, not in the view. This is `session.view`'s rule ("The
///   view holds only blocks that are in a window. `session.list_blocks` also
///   lists detached blocks", rex-api/session.view.txt), and what the v2.1
///   daemon does with them when it migrates the tree. They are not given
///   windows of their own, because v2.0 never showed them as tabs.
/// - The window is `window:<session_id>` and the layer `layer:<session_id>`,
///   derived rather than minted so they stay stable between fetches.
///
/// The tree conversion follows the v2.1 daemon's migration of the same tree
/// (`migrate_layout_tree` in kore-proto `object_model.rs`, PROTOCOL_V2.md
/// "Migration from the v2.0 layout tree"), and the tests check it against
/// that function's output:
/// - `dir: "col"` becomes `vertical`; `"row"` and anything else become `horizontal`.
/// - `a` becomes `before` and `b` becomes `after`; rects come from the
///   ratios with Rust `split_rect` arithmetic.
/// - A ratio outside (0, 1) becomes 0.5; any other ratio is kept as is.
/// - Leaves naming no block passed in are dropped, and a split left with one
///   child collapses into it, as migration does with no peer pending. Pass
///   `keepUnknownLeaves: true` to keep them as unreachable blocks
///   (`reachable: false`, no host), as migration does while a peer hasn't
///   answered (labeled `Block <last 8 hex digits>`): use it when `blocks`
///   may lack a remote node's blocks.
/// - If `zoomed_block` names a placed block, focus moves to it and it is both
///   `tiled_zoomed_block_id` and `zoomed_block_id`. Otherwise the zoom is
///   dropped, and `focused_block` is the focus if the tree places it, else
///   the first leaf.
/// - Blocks get `creator_name` `kore.terminal` and flavor `kore.terminal.shell`.
/// - An empty tree gives a session with no windows.
///
/// Where it differs from the migration: split IDs keep the v2.0 `id` (such
/// as `sp-3`) instead of a minted `split:<uuid>`; `revision` is the tree's
/// revision with no restore jump; unknown v2.0 node types are dropped instead
/// of failing; and the session is the caller's, not a new `default` one.
///
/// What v2.0 cannot express, so the view never contains it:
/// - More than one window, window labels (`label` is empty), and an
///   active-window choice (the one window is active).
/// - Floating layers, minimized layers, and a floating zoom: the window has
///   exactly one tiled layer.
/// - Real v2.1 sessions: v2.0 `session_id`s are not shown anywhere, and the
///   session label is whatever the caller passes.
/// - Block ownership (`owner`) and `node_id`; `reachable` is set only for
///   kept unknown leaves. `host_id` is the v2.0 `host_id` (a hostname), not a
///   v2.1 machine UUID.
/// - Block labels: `label` is the v2.0 `custom_title` when set, else `name`.
public enum KoreObjectModelAdapter {
    /// `kore.terminal`, the v2.1 terminal creator (Rust `TERMINAL_CREATOR`).
    public static let terminalCreator = "kore.terminal"
    /// `kore.terminal.shell` (Rust `TERMINAL_SHELL_FLAVOR`).
    public static let terminalShellFlavor = "kore.terminal.shell"

    /// One host's tree and blocks as a session named after the host: the
    /// session ID is the host's `host_id`, and the label its `label`, or its
    /// `hostname` when the label is empty.
    public static func adapt(blocks: [KoreBlock], tree: KoreLayoutTree?, host: KoreHost, keepUnknownLeaves: Bool = false) -> KoreAdaptedObjectModel {
        adapt(blocks: blocks, tree: tree, sessionID: host.hostID, label: host.label.isEmpty ? host.hostname : host.label, keepUnknownLeaves: keepUnknownLeaves)
    }

    /// One host's tree and blocks as one synthetic session.
    /// - Parameters:
    ///   - blocks: the blocks the tree may name, of every v2.0 session.
    ///   - tree: the host's layout tree, or nil if there is none.
    public static func adapt(blocks: [KoreBlock], tree: KoreLayoutTree?, sessionID: String, label: String, keepUnknownLeaves: Bool = false) -> KoreAdaptedObjectModel {
        let byID = Dictionary(blocks.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let pruned = tree?.root.flatMap { prune($0, keep: { keepUnknownLeaves || byID[$0] != nil }) }
        let windowID = "window:\(sessionID)"
        var view = KoreSessionView(revision: tree?.revision ?? 0, sessionID: sessionID, label: label)
        var placed: [String] = []
        if let pruned {
            let layout = node(pruned, rect: .full)
            placed = layout.blockIDs
            let tiledZoom = tree?.zoomedBlock.flatMap { placed.contains($0) ? $0 : nil }
            let focused = tiledZoom ?? tree?.focusedBlock.flatMap { placed.contains($0) ? $0 : nil } ?? placed[0]
            let views = placed.map { id in byID[id].map(blockView) ?? unknownBlockView(id) }
            let layer = KoreLayerView(layerID: "layer:\(sessionID)", kind: .tiled, bounds: .full, layout: layout, blocks: views)
            view.windows = [KoreWindowView(windowID: windowID, label: "", focusedBlockID: focused, layers: [layer],
                                           tiledZoomedBlockID: tiledZoom, zoomedBlockID: tiledZoom)]
            view.activeWindowID = windowID
        }
        let placedSet = Set(placed)
        var listed: [KoreBlockView] = byID.values.map(blockView)
        listed += (view.windows.first?.layers[0].blocks ?? []).filter { byID[$0.blockID] == nil }
        let list = listed.sorted { $0.blockID < $1.blockID }.map { v -> KoreBlockListing in
            let isPlaced = placedSet.contains(v.blockID)
            return KoreBlockListing(blockID: v.blockID, label: v.label, creatorName: v.creatorName, flavor: v.flavor, hostID: v.hostID,
                                    placement: isPlaced ? .placed : .detached, windowID: isPlaced ? windowID : nil, reachable: v.reachable)
        }
        return KoreAdaptedObjectModel(view: view, blocks: list,
                                      detachedBlockIDs: list.filter { $0.placement == .detached }.map(\.blockID))
    }

    /// The v2.1 block summary of a v2.0 block.
    public static func blockView(_ block: KoreBlock) -> KoreBlockView {
        let custom = block.customTitle ?? ""
        return KoreBlockView(blockID: block.id, label: custom.isEmpty ? block.name : custom,
                             creatorName: terminalCreator, flavor: terminalShellFlavor, hostID: block.hostID)
    }

    /// A kept leaf naming no known block, as migration keeps one while a
    /// peer hasn't answered: the terminal creator, no host, labeled like
    /// Rust `default_label("Block", id)`, and unreachable.
    static func unknownBlockView(_ id: String) -> KoreBlockView {
        KoreBlockView(blockID: id, label: defaultLabel("Block", id), creatorName: terminalCreator, flavor: terminalShellFlavor, reachable: false)
    }

    /// Rust `default_label`: the prefix and the last eight hex digits of the ID's body.
    static func defaultLabel(_ prefix: String, _ id: String) -> String {
        let body = id.firstIndex(of: ":").map { id[id.index(after: $0)...] } ?? Substring(id)
        let hex = body.filter(\.isHexDigit).lowercased()
        return "\(prefix) \(hex.suffix(8))"
    }

    private indirect enum Pruned {
        case leaf(String)
        case split(id: String, direction: KoreSplitDirection, ratio: Double, before: Pruned, after: Pruned)
    }

    private static func prune(_ n: KoreLayoutNode, keep: (String) -> Bool) -> Pruned? {
        switch n {
        case .leaf(let id):
            return keep(id) ? .leaf(id) : nil
        case let .split(id, dir, ratio, a, b):
            switch (prune(a, keep: keep), prune(b, keep: keep)) {
            case let (before?, after?):
                return .split(id: id, direction: dir == "col" ? .vertical : .horizontal,
                              ratio: koreRatioIsValid(ratio) ? ratio : 0.5, before: before, after: after)
            case let (one, other):
                return one ?? other
            }
        case .unknown:
            return nil
        }
    }

    /// Rust `TreeNode::to_view`: each node with its rect, from `split_rect`.
    private static func node(_ p: Pruned, rect: KoreRect) -> KoreViewLayoutNode {
        switch p {
        case .leaf(let id):
            return KoreViewLayoutNode(rect: rect, blockID: id)
        case let .split(id, direction, ratio, before, after):
            let (rb, ra) = rect.split(direction, ratio: ratio)
            return KoreViewLayoutNode(rect: rect, split: KoreViewSplit(splitID: id, direction: direction, ratio: ratio,
                                                                       before: node(before, rect: rb), after: node(after, rect: ra)))
        }
    }
}
