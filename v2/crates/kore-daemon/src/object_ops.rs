//! Pure, deterministic Kore v2.1 Object Model state-machine operations
//! (`PROTOCOL_V2.md` §Entities and IDs, §Invariants, §Lifecycle per entity,
//! §Focus model and focus history, §Undo, §Limits).
//!
//! Every mutating operation in this module operates purely on `&mut ObjectModelStore`
//! (with zero I/O, zero async, and zero locks), returns the exact ordered `Vec<Event>`
//! and metadata required by the daemon, and is checked against
//! `ObjectModelStore::check_invariants()`.

use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

use kore_proto::object_model::{
    canonical_terminal_name, default_label, is_terminal_creator, ratio_is_valid, split_rect,
    validate_label, validate_panel_config, ActiveWindowPayload, AnyId, BlockCloseRequest,
    BlockCloseResponse, BlockConfigChangedPayload, BlockEntity, BlockId, BlockRef, BlockSpec,
    CloseWindowRequest, CreatedWindow, ErrorCode, Event, FloatBlockRequest, FocusDirection,
    FocusDirectionRequest, FocusPlace, FocusWindowRequest, HostId, LabelPayload, LayerEntity,
    LayerId, LayerKind, LayerRequest, LayerResponse, LayerState, LayoutSpec, MoveBlockRequest,
    MoveBlockResponse, MoveWindowRequest, NewBlockResponse, NewLayerRequest, NewLayerResponse,
    NewSplitRequest, NewSplitResponse, NewWindowRequest, NewWindowResponse, NodeId,
    ObjectModelStore, Rect, ResizeLayerRequest, ResizePaneRequest, RestackLayerRequest,
    RevisionPayload, RevisionResponse, RpcError, ServerLimits, SessionCreateRequest,
    SessionCreateResponse, SessionCreatedPayload, SessionEntity, SessionEvent,
    SessionEventEnvelope, SessionId, SessionMoveRequest, SessionMovedPayload, SessionRef,
    SessionSetLabelRequest, SessionSummary, SetBlockConfigRequest, SetBlockLabelRequest,
    SetLayerStateRequest, SetWindowLabelRequest, Side, SplitDirection, SplitId, SwapBlocksRequest,
    TransferWindowRequest, TransferWindowResponse, TreeNode, WindowEntity, WindowId, WindowLabelPayload,
    WindowRef, WrapRequest, ZoomBlockRequest, ZoomBlockResponse, BROWSER_CREATOR, BROWSER_FLAVOR,
    FILE_CREATOR, FILE_FLAVOR, FULL_RECT, LABEL_MAX_CHARS, PANEL_CREATOR, TERMINAL_CREATOR,
    TERMINAL_SHELL_FLAVOR,
};

use crate::identity::mint_uuid_v7;

const ADJECTIVES: &[&str] = &[
    "amber", "brisk", "calm", "cedar", "clear", "cobalt", "coral", "crisp", "dusk", "ember",
    "fern", "frost", "gentle", "golden", "harbor", "hazel", "ivory", "jade", "linden", "lunar",
    "maple", "misty", "mossy", "noble", "ochre", "olive", "opal", "pine", "quiet", "river",
    "sage", "silver", "slate", "solar", "spruce", "still", "stone", "sunny", "swift", "tidal",
    "timber", "velvet", "verdant", "warm", "wild", "willow", "winter", "zephyr",
];

const NOUNS: &[&str] = &[
    "arch", "bay", "birch", "bluff", "brook", "canyon", "cliff", "cloud", "coast", "cove",
    "creek", "crest", "dale", "delta", "dune", "field", "fjord", "forest", "garden", "glade",
    "glen", "grove", "haven", "heath", "hill", "inlet", "island", "knoll", "lagoon", "lake",
    "ledge", "meadow", "mesa", "moor", "orchard", "pass", "peak", "plain", "pond", "prairie",
    "rapids", "reef", "ridge", "shore", "spring", "summit", "trail", "valley",
];

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn mint_session_id() -> SessionId {
    SessionId::from_uuid(mint_uuid_v7())
}

pub fn mint_window_id() -> WindowId {
    WindowId::from_uuid(mint_uuid_v7())
}

pub fn mint_layer_id() -> LayerId {
    LayerId::from_uuid(mint_uuid_v7())
}

pub fn mint_split_id() -> SplitId {
    SplitId::from_uuid(mint_uuid_v7())
}

pub fn mint_block_id() -> BlockId {
    BlockId::from_uuid(mint_uuid_v7())
}

/// Choose a unique server-assigned session label such as `quiet-meadow`.
pub fn pick_auto_session_label(store: &ObjectModelStore) -> String {
    let existing: BTreeSet<String> = store
        .sessions
        .iter()
        .map(|s| s.label.to_lowercase())
        .collect();
    let seed = (mint_uuid_v7() & 0xffff_ffff) as usize;
    let total = ADJECTIVES.len() * NOUNS.len();
    for step in 0..total {
        let idx = (seed + step) % total;
        let cand = format!("{}-{}", ADJECTIVES[idx / NOUNS.len()], NOUNS[idx % NOUNS.len()]);
        if !existing.contains(&cand) {
            return cand;
        }
    }
    for n in 1usize.. {
        let cand = format!("session-{n}");
        if !existing.contains(&cand) {
            return cand;
        }
    }
    unreachable!()
}

/// Validate a supported block flavor (accepting Rex `com.superlogical.terminal*` aliases,
/// ergonomic shorthands `"terminal"` / `"file"` / `"browser"`, and extensible `"kore.panel.*"`
/// / `"custom:*"` virtual panels) and return `(canonical_creator_name, canonical_flavor, short_default_label)`.
pub fn validate_flavor(raw: &str) -> Result<(String, String, String), RpcError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "block flavor must not be empty",
        ));
    }
    let canon = canonical_terminal_name(trimmed).into_owned();
    if canon == TERMINAL_SHELL_FLAVOR || trimmed == "terminal" || trimmed == "shell" {
        return Ok((
            TERMINAL_CREATOR.to_string(),
            TERMINAL_SHELL_FLAVOR.to_string(),
            "shell".to_string(),
        ));
    }
    if matches!(trimmed, "file" | "files" | "kore.file" | "kore.file.browser") {
        return Ok((
            FILE_CREATOR.to_string(),
            FILE_FLAVOR.to_string(),
            "file".to_string(),
        ));
    }
    if matches!(trimmed, "browser" | "web" | "kore.browser" | "kore.browser.view") {
        return Ok((
            BROWSER_CREATOR.to_string(),
            BROWSER_FLAVOR.to_string(),
            "browser".to_string(),
        ));
    }
    if let Some(custom_name) = trimmed
        .strip_prefix("kore.panel.")
        .or_else(|| trimmed.strip_prefix("custom:"))
    {
        let clean = custom_name.trim();
        if clean.is_empty() || clean.chars().any(char::is_control) {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!("invalid custom panel flavor {raw:?}"),
            ));
        }
        return Ok((
            PANEL_CREATOR.to_string(),
            trimmed.to_string(),
            clean.to_string(),
        ));
    }
    if trimmed == crate::api::schema::TUNNEL_DIAL_FLAVOR || trimmed == "kore.tunnel.dial" {
        return Ok((
            crate::api::schema::TUNNEL_CREATOR.to_string(),
            crate::api::schema::TUNNEL_DIAL_FLAVOR.to_string(),
            "tunnel-dial".to_string(),
        ));
    }
    if trimmed == crate::api::schema::TUNNEL_LISTEN_FLAVOR || trimmed == "kore.tunnel.listen" {
        return Ok((
            crate::api::schema::TUNNEL_CREATOR.to_string(),
            crate::api::schema::TUNNEL_LISTEN_FLAVOR.to_string(),
            "tunnel-listen".to_string(),
        ));
    }
    // Check if the creator part is recognized at all; unknown flavor always returns `not_found`.
    Err(RpcError::new(
        ErrorCode::NotFound,
        format!("unknown block flavor {raw:?}"),
    ))
}

/// Validate a label using Rex's shared rules (trimmed, <= 128 chars, no control chars).
pub fn validate_entity_label(raw: &str) -> Result<String, RpcError> {
    validate_label(raw, LABEL_MAX_CHARS)
        .map_err(|msg| RpcError::new(ErrorCode::BadRequest, msg))
}

/// Prepared block descriptor ready to be placed into `ObjectModelStore` once its
/// PTY has been started.
#[derive(Debug, Clone)]
pub struct PreparedBlock {
    pub block_id: BlockId,
    pub label: String,
    pub creator_name: String,
    pub flavor: String,
    pub host_id: HostId,
    pub node_id: NodeId,
    pub window_id: Option<WindowId>,
    pub options: Option<serde_json::Value>,
    pub panel_config: Option<serde_json::Value>,
    pub created_at_ms: u64,
}

impl PreparedBlock {
    pub fn into_entity(self, session_id: SessionId) -> BlockEntity {
        BlockEntity {
            block_id: self.block_id,
            session_id,
            label: self.label,
            creator_name: self.creator_name,
            flavor: self.flavor,
            host_id: self.host_id,
            node_id: Some(self.node_id),
            legacy_node_ip: None,
            options: self.options,
            panel_config: self.panel_config,
            created_at_ms: self.created_at_ms,
            last_exit: None,
        }
    }
}

/// Prepare a single `BlockSpec` (validate flavor, label, and `panel_config`; mint UUIDv7 `BlockId`).
pub fn prepare_block_spec(
    spec: &BlockSpec,
    host_id: &HostId,
    node_id: &NodeId,
) -> Result<PreparedBlock, RpcError> {
    let (creator_name, flavor, default_short) = validate_flavor(&spec.flavor)?;
    let panel_config = validate_panel_config(spec.panel_config.as_ref())
        .map_err(|msg| RpcError::new(ErrorCode::BadRequest, msg))?;
    let block_id = mint_block_id();
    let label = match spec.label.as_deref() {
        Some(l) => {
            let clean = validate_entity_label(l)?;
            if clean.is_empty() {
                default_short
            } else {
                clean
            }
        }
        None => default_short,
    };
    Ok(PreparedBlock {
        block_id,
        label,
        creator_name,
        flavor,
        host_id: host_id.clone(),
        node_id: node_id.clone(),
        window_id: None,
        options: spec.options.clone(),
        panel_config,
        created_at_ms: now_ms(),
    })
}

/// Validate a `LayoutSpec` completely (ratios, flavors, labels) and mint `PreparedBlock`s
/// in layout order (`before` ahead of `after`).
pub fn prepare_layout_blocks(
    spec: &LayoutSpec,
    host_id: &HostId,
    node_id: &NodeId,
) -> Result<Vec<PreparedBlock>, RpcError> {
    spec.validate()
        .map_err(|msg| RpcError::new(ErrorCode::BadRequest, msg))?;
    let mut out = Vec::new();
    for b in spec.blocks() {
        out.push(prepare_block_spec(b, host_id, node_id)?);
    }
    Ok(out)
}

/// Compile a `LayoutSpec` into a `TreeNode` consuming `blocks` in exact layout order.
/// Returns `(root, split_ids_in_layout_order)`.
pub fn compile_layout_tree(
    spec: &LayoutSpec,
    blocks: &[BlockId],
) -> Result<(TreeNode, Vec<SplitId>), RpcError> {
    let mut cursor = 0usize;
    let mut splits = Vec::new();
    fn walk(
        spec: &LayoutSpec,
        blocks: &[BlockId],
        cursor: &mut usize,
        splits: &mut Vec<SplitId>,
    ) -> Result<TreeNode, RpcError> {
        match spec {
            LayoutSpec::Block(_) => {
                let id = blocks
                    .get(*cursor)
                    .ok_or_else(|| RpcError::new(ErrorCode::Internal, "prepared block count mismatch"))?;
                *cursor += 1;
                Ok(TreeNode::Block {
                    block_id: id.clone(),
                })
            }
            LayoutSpec::Split(s) => {
                let ratio = s.ratio.unwrap_or(0.5);
                if !ratio_is_valid(ratio) {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        format!("split ratio {ratio} must be strictly between 0 and 1"),
                    ));
                }
                let split_id = mint_split_id();
                splits.push(split_id.clone());
                let before = walk(&s.before, blocks, cursor, splits)?;
                let after = walk(&s.after, blocks, cursor, splits)?;
                Ok(TreeNode::Split {
                    split_id,
                    direction: s.direction,
                    ratio,
                    before: Box::new(before),
                    after: Box::new(after),
                })
            }
        }
    }
    let node = walk(spec, blocks, &mut cursor, &mut splits)?;
    Ok((node, splits))
}

// ---------------------------------------------------------------------------
// Recorded undo snapshots (in-memory only, 60s TTL)
// ---------------------------------------------------------------------------

/// Recorded parent split of a block closed with `undoable: true` so `client.undo_close`
/// can restore it at its exact previous position (`PROTOCOL_V2.md` §Undo).
#[derive(Debug, Clone)]
pub struct ParentSplitUndo {
    pub split_id: SplitId,
    pub direction: SplitDirection,
    pub ratio: f64,
    /// Side the closed block occupied (`Before` or `After`).
    pub side: Side,
    /// Block IDs that were on the opposite side of `split_id` at close time.
    pub sibling_block_ids: Vec<BlockId>,
}

/// Held block closed with `block.close { undoable: true }`.
#[derive(Debug, Clone)]
pub struct HeldBlock {
    pub block: BlockEntity,
    pub window_id: WindowId,
    pub window_label: String,
    pub window_index: usize,
    pub layer_id: LayerId,
    pub layer_kind: LayerKind,
    pub layer_bounds: Rect,
    pub layer_stack_index: usize,
    pub parent_split: Option<ParentSplitUndo>,
}

/// Held window closed with `session.close_window { undoable: true }`.
#[derive(Debug, Clone)]
pub struct HeldWindow {
    pub session_id: SessionId,
    pub window_index: usize,
    pub window: WindowEntity,
    pub blocks: Vec<BlockEntity>,
}

/// Held session destroyed with `session.destroy { undoable: true }`.
#[derive(Debug, Clone)]
pub struct HeldSession {
    pub session_index: usize,
    pub session: SessionEntity,
    pub blocks: Vec<BlockEntity>,
}

/// Outcome of a pure store mutation.
#[derive(Debug)]
pub struct OpOutput<T> {
    pub value: T,
    pub events: Vec<Event>,
    /// If the active window's focused block in a session changed due to this call,
    /// the daemon records this in the caller's `FocusHistory`.
    pub focus_push: Option<FocusPlace>,
    /// Local PTYs that must be hung up AFTER the store commit succeeds.
    pub kill_blocks: Vec<BlockId>,
}

impl<T> OpOutput<T> {
    pub fn simple(value: T, events: Vec<Event>) -> Self {
        Self {
            value,
            events,
            focus_push: None,
            kill_blocks: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Internal helpers: events, sorting, tree operations, focus & zoom invariants
// ---------------------------------------------------------------------------

pub fn sess_event(session_id: &SessionId, event: SessionEvent) -> Event {
    Event::SessionEvent(SessionEventEnvelope {
        session_id: session_id.clone(),
        event,
    })
}

fn insert_block_sorted(store: &mut ObjectModelStore, entity: BlockEntity) {
    match store
        .blocks
        .binary_search_by(|b| b.block_id.cmp(&entity.block_id))
    {
        Ok(idx) => store.blocks[idx] = entity,
        Err(idx) => store.blocks.insert(idx, entity),
    }
}

fn insert_detached_sorted(sess: &mut SessionEntity, id: BlockId) {
    if let Err(idx) = sess.detached_block_ids.binary_search(&id) {
        sess.detached_block_ids.insert(idx, id);
    }
}

fn all_split_ids_in_store(store: &ObjectModelStore) -> BTreeSet<SplitId> {
    let mut set = BTreeSet::new();
    for s in &store.sessions {
        for w in &s.windows {
            for l in &w.layers {
                if let Some(ref r) = l.root {
                    for sp in r.split_ids() {
                        set.insert(sp.clone());
                    }
                }
            }
        }
    }
    set
}

fn all_layer_ids_in_store(store: &ObjectModelStore) -> BTreeSet<LayerId> {
    let mut set = BTreeSet::new();
    for s in &store.sessions {
        for w in &s.windows {
            for l in &w.layers {
                set.insert(l.layer_id.clone());
            }
        }
    }
    set
}

fn session_idx(store: &ObjectModelStore, sid: &SessionId) -> Result<usize, RpcError> {
    store
        .sessions
        .iter()
        .position(|s| &s.session_id == sid)
        .ok_or_else(|| RpcError::new(ErrorCode::SessionNotFound, format!("no session {sid}")))
}

fn active_focus_place(sess: &SessionEntity) -> Option<FocusPlace> {
    let aid = sess.active_window_id.as_ref()?;
    let w = sess.windows.iter().find(|w| &w.window_id == aid)?;
    let bid = w.focused_block_id.as_ref()?;
    Some(FocusPlace {
        session_id: sess.session_id.clone(),
        window_id: w.window_id.clone(),
        block_id: bid.clone(),
    })
}

/// Set focus inside `w` to `block_id` (which MUST already be in a visible layer of `w`),
/// maintaining `layer_focus_order`, `last_focused_block_id`, and the dual tiled/floating
/// zoom invariant (Invariant 7).
pub fn set_window_focus(w: &mut WindowEntity, block_id: &BlockId) {
    let Some(li) = w
        .layers
        .iter()
        .position(|l| l.root.as_ref().is_some_and(|r| r.contains_block(block_id)))
    else {
        return;
    };
    let layer_id = w.layers[li].layer_id.clone();
    let layer_kind = w.layers[li].kind;
    w.layers[li].last_focused_block_id = Some(block_id.clone());
    w.layer_focus_order.retain(|id| id != &layer_id);
    w.layer_focus_order.push(layer_id);
    w.focused_block_id = Some(block_id.clone());

    match layer_kind {
        LayerKind::Tiled => {
            if w.tiled_zoomed_block_id.as_ref() == Some(block_id) {
                w.zoomed_block_id = Some(block_id.clone());
            } else {
                // Moving focus to a different tiled block ends tiled zoom.
                w.tiled_zoomed_block_id = None;
                w.zoomed_block_id = None;
            }
        }
        LayerKind::Floating => {
            // Tiled zoom stays intact behind a floating layer; floating zoom ends
            // if focus moved off the previously zoomed floating block.
            if w.zoomed_block_id.as_ref() != Some(block_id) {
                w.zoomed_block_id = None;
            }
        }
    }
}

/// Ensure a non-empty window satisfies Invariants 4 & 7 after removing/minimizing
/// blocks or layers. Restores frontmost minimized layer if all visible layers are
/// empty, then selects focus from `layer_focus_order` if current focus is invalid.
pub fn repair_window_focus(w: &mut WindowEntity) {
    // Prune empty floating layers (tiled layer at index 0 is always preserved).
    if w.layers.len() > 1 {
        let tiled = w.layers.remove(0);
        w.layers.retain(|l| l.root.is_some());
        w.layers.insert(0, tiled);
    }
    let live_layers: BTreeSet<LayerId> = w.layers.iter().map(|l| l.layer_id.clone()).collect();
    w.layer_focus_order.retain(|lid| live_layers.contains(lid));

    for l in &mut w.layers {
        if let Some(ref lf) = l.last_focused_block_id {
            if !l.root.as_ref().is_some_and(|r| r.contains_block(lf)) {
                l.last_focused_block_id = None;
            }
        }
    }

    // Invariant 4: keep at least one visible block by restoring frontmost minimized layer.
    if w.layers
        .iter()
        .all(|l| l.root.is_none() || l.state == Some(LayerState::Minimized))
    {
        if let Some(l) = w.layers.iter_mut().rev().find(|l| l.root.is_some()) {
            l.state = None;
        }
    }

    // Check tiled zoom still lives in tiled layer.
    if let Some(ref tz) = w.tiled_zoomed_block_id {
        if !w
            .layers
            .first()
            .and_then(|l| l.root.as_ref())
            .is_some_and(|r| r.contains_block(tz))
        {
            w.tiled_zoomed_block_id = None;
        }
    }

    let focus_ok = w.focused_block_id.as_ref().is_some_and(|fid| {
        w.layer_of(fid)
            .is_some_and(|l| l.state != Some(LayerState::Minimized))
    });

    if !focus_ok {
        let visible = |l: &LayerEntity| l.root.is_some() && l.state != Some(LayerState::Minimized);
        let target_layer_idx = w
            .layer_focus_order
            .iter()
            .rev()
            .filter_map(|lid| w.layers.iter().position(|l| &l.layer_id == lid))
            .find(|&idx| visible(&w.layers[idx]))
            .or_else(|| w.layers.iter().position(visible));

        if let Some(li) = target_layer_idx {
            let l = &w.layers[li];
            let next_block = w
                .tiled_zoomed_block_id
                .clone()
                .filter(|_| l.kind == LayerKind::Tiled)
                .or_else(|| l.last_focused_block_id.clone())
                .or_else(|| l.block_ids().first().map(|b| (*b).clone()));
            if let Some(bid) = next_block {
                set_window_focus(w, &bid);
                return;
            }
        }
        w.focused_block_id = None;
        w.zoomed_block_id = None;
        return;
    }

    // Current focus is valid; ensure zoom invariants hold with respect to it.
    let fid = w.focused_block_id.clone().unwrap();
    if let Some(layer) = w.layer_of(&fid) {
        match layer.kind {
            LayerKind::Tiled => {
                if w.tiled_zoomed_block_id.as_ref() == Some(&fid) {
                    w.zoomed_block_id = Some(fid);
                } else {
                    w.tiled_zoomed_block_id = None;
                    w.zoomed_block_id = None;
                }
            }
            LayerKind::Floating => {
                if w.zoomed_block_id.as_ref() != Some(&fid) {
                    w.zoomed_block_id = None;
                }
            }
        }
    }
}

/// Remove `block_id` from a `TreeNode`, returning `(new_root, removed_split_id)`.
fn remove_leaf_tracking_split(
    node: TreeNode,
    target: &BlockId,
) -> (Option<TreeNode>, Option<SplitId>) {
    match node {
        TreeNode::Block { ref block_id } if block_id == target => (None, None),
        TreeNode::Block { .. } => (Some(node), None),
        TreeNode::Split {
            split_id,
            direction,
            ratio,
            before,
            after,
        } => {
            let (nb, rem_b) = remove_leaf_tracking_split(*before, target);
            let (na, rem_a) = remove_leaf_tracking_split(*after, target);
            match (nb, na) {
                (Some(b), Some(a)) => (
                    Some(TreeNode::Split {
                        split_id,
                        direction,
                        ratio,
                        before: Box::new(b),
                        after: Box::new(a),
                    }),
                    rem_b.or(rem_a),
                ),
                (Some(surviving), None) | (None, Some(surviving)) => {
                    (Some(surviving), rem_b.or(rem_a).or(Some(split_id)))
                }
                (None, None) => (None, rem_b.or(rem_a).or(Some(split_id))),
            }
        }
    }
}

/// Capture the direct parent split of `target` before removing it (for undo placement).
fn find_parent_split_for_undo(node: &TreeNode, target: &BlockId) -> Option<ParentSplitUndo> {
    match node {
        TreeNode::Block { .. } => None,
        TreeNode::Split {
            split_id,
            direction,
            ratio,
            before,
            after,
        } => {
            if matches!(before.as_ref(), TreeNode::Block { block_id } if block_id == target) {
                return Some(ParentSplitUndo {
                    split_id: split_id.clone(),
                    direction: *direction,
                    ratio: *ratio,
                    side: Side::Before,
                    sibling_block_ids: after.block_ids().into_iter().cloned().collect(),
                });
            }
            if matches!(after.as_ref(), TreeNode::Block { block_id } if block_id == target) {
                return Some(ParentSplitUndo {
                    split_id: split_id.clone(),
                    direction: *direction,
                    ratio: *ratio,
                    side: Side::After,
                    sibling_block_ids: before.block_ids().into_iter().cloned().collect(),
                });
            }
            find_parent_split_for_undo(before, target)
                .or_else(|| find_parent_split_for_undo(after, target))
        }
    }
}

/// Wrap the node matching `anchor_id` (a `BlockId` OR `SplitId`) in a new `TreeNode::Split`.
fn split_node_at_anchor(
    node: TreeNode,
    anchor_id: &str,
    new_subtree: TreeNode,
    outer_split_id: SplitId,
    direction: SplitDirection,
    side: Side,
    ratio: f64,
) -> (TreeNode, bool) {
    let is_match = match &node {
        TreeNode::Block { block_id } => block_id.as_str() == anchor_id,
        TreeNode::Split { split_id, .. } => split_id.as_str() == anchor_id,
    };
    if is_match {
        let (before, after) = match side {
            Side::Before => (Box::new(new_subtree), Box::new(node)),
            Side::After => (Box::new(node), Box::new(new_subtree)),
        };
        return (
            TreeNode::Split {
                split_id: outer_split_id,
                direction,
                ratio,
                before,
                after,
            },
            true,
        );
    }
    match node {
        TreeNode::Block { .. } => (node, false),
        TreeNode::Split {
            split_id,
            direction: dir,
            ratio: r,
            before,
            after,
        } => {
            let (b_node, found_b) = split_node_at_anchor(
                *before,
                anchor_id,
                new_subtree.clone(),
                outer_split_id.clone(),
                direction,
                side,
                ratio,
            );
            if found_b {
                return (
                    TreeNode::Split {
                        split_id,
                        direction: dir,
                        ratio: r,
                        before: Box::new(b_node),
                        after,
                    },
                    true,
                );
            }
            let (a_node, found_a) = split_node_at_anchor(
                *after,
                anchor_id,
                new_subtree,
                outer_split_id,
                direction,
                side,
                ratio,
            );
            (
                TreeNode::Split {
                    split_id,
                    direction: dir,
                    ratio: r,
                    before: Box::new(b_node),
                    after: Box::new(a_node),
                },
                found_a,
            )
        }
    }
}

fn tree_contains_anchor(node: &TreeNode, anchor_id: &str) -> bool {
    match node {
        TreeNode::Block { block_id } => block_id.as_str() == anchor_id,
        TreeNode::Split {
            split_id,
            before,
            after,
            ..
        } => {
            split_id.as_str() == anchor_id
                || tree_contains_anchor(before, anchor_id)
                || tree_contains_anchor(after, anchor_id)
        }
    }
}

fn replace_leaf_id(node: &mut TreeNode, from: &BlockId, to: &BlockId) {
    match node {
        TreeNode::Block { block_id } => {
            if block_id == from {
                *block_id = to.clone();
            }
        }
        TreeNode::Split { before, after, .. } => {
            replace_leaf_id(before, from, to);
            replace_leaf_id(after, from, to);
        }
    }
}

fn swap_two_leaves_in_tree(node: &mut TreeNode, a: &BlockId, b: &BlockId) {
    match node {
        TreeNode::Block { block_id } => {
            if block_id == a {
                *block_id = b.clone();
            } else if block_id == b {
                *block_id = a.clone();
            }
        }
        TreeNode::Split { before, after, .. } => {
            swap_two_leaves_in_tree(before, a, b);
            swap_two_leaves_in_tree(after, a, b);
        }
    }
}

/// Find and update the innermost split with `direction` having `before_id` in `before`
/// and `after_id` in `after`. Returns `true` if updated.
fn resize_innermost_split(
    node: &mut TreeNode,
    direction: SplitDirection,
    before_id: &BlockId,
    after_id: &BlockId,
    new_ratio: f64,
) -> bool {
    let TreeNode::Split {
        direction: dir,
        ratio,
        before,
        after,
        ..
    } = node
    else {
        return false;
    };
    // Try children first so we always hit the INNERMOST matching split.
    if before.contains_block(before_id) && before.contains_block(after_id) {
        if resize_innermost_split(before, direction, before_id, after_id, new_ratio) {
            return true;
        }
    }
    if after.contains_block(before_id) && after.contains_block(after_id) {
        if resize_innermost_split(after, direction, before_id, after_id, new_ratio) {
            return true;
        }
    }
    if *dir == direction && before.contains_block(before_id) && after.contains_block(after_id) {
        *ratio = new_ratio;
        return true;
    }
    false
}

/// Collect `(block_id, rect, layer_index)` for all blocks in a tree.
fn collect_tree_rects(node: &TreeNode, rect: Rect, layer_idx: usize, out: &mut Vec<(BlockId, Rect, usize)>) {
    match node {
        TreeNode::Block { block_id } => out.push((block_id.clone(), rect, layer_idx)),
        TreeNode::Split {
            direction,
            ratio,
            before,
            after,
            ..
        } => {
            let (rb, ra) = split_rect(rect, *direction, *ratio);
            collect_tree_rects(before, rb, layer_idx, out);
            collect_tree_rects(after, ra, layer_idx, out);
        }
    }
}

/// Split the smallest subtree containing all `surviving` block IDs for undo re-insertion.
fn split_smallest_covering(
    node: TreeNode,
    surviving: &BTreeSet<BlockId>,
    restored_block: &BlockId,
    split_id: SplitId,
    direction: SplitDirection,
    ratio: f64,
    side: Side,
) -> TreeNode {
    fn contains_all(n: &TreeNode, set: &BTreeSet<BlockId>) -> bool {
        let present: BTreeSet<&BlockId> = n.block_ids().into_iter().collect();
        set.iter().all(|id| present.contains(id))
    }

    if let TreeNode::Split {
        split_id: cur_id,
        direction: cur_dir,
        ratio: cur_ratio,
        before,
        after,
    } = node
    {
        if contains_all(&before, surviving) {
            let nb = split_smallest_covering(
                *before,
                surviving,
                restored_block,
                split_id,
                direction,
                ratio,
                side,
            );
            return TreeNode::Split {
                split_id: cur_id,
                direction: cur_dir,
                ratio: cur_ratio,
                before: Box::new(nb),
                after,
            };
        }
        if contains_all(&after, surviving) {
            let na = split_smallest_covering(
                *after,
                surviving,
                restored_block,
                split_id,
                direction,
                ratio,
                side,
            );
            return TreeNode::Split {
                split_id: cur_id,
                direction: cur_dir,
                ratio: cur_ratio,
                before,
                after: Box::new(na),
            };
        }
        let whole = TreeNode::Split {
            split_id: cur_id,
            direction: cur_dir,
            ratio: cur_ratio,
            before,
            after,
        };
        let leaf = TreeNode::Block {
            block_id: restored_block.clone(),
        };
        let (b, a) = match side {
            Side::Before => (Box::new(leaf), Box::new(whole)),
            Side::After => (Box::new(whole), Box::new(leaf)),
        };
        return TreeNode::Split {
            split_id,
            direction,
            ratio,
            before: b,
            after: a,
        };
    }

    let leaf = TreeNode::Block {
        block_id: restored_block.clone(),
    };
    let (b, a) = match side {
        Side::Before => (Box::new(leaf), Box::new(node)),
        Side::After => (Box::new(node), Box::new(leaf)),
    };
    TreeNode::Split {
        split_id,
        direction,
        ratio,
        before: b,
        after: a,
    }
}

// ---------------------------------------------------------------------------
// 1. Sessions
// ---------------------------------------------------------------------------

/// `session.create`: atomically create a session with optional `initial_windows`.
/// Emits ONLY `session_created` once all initial windows are ready.
pub fn op_session_create(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    held_blocks: usize,
    req: &SessionCreateRequest,
    session_id: SessionId,
    prepared_windows: Vec<(Option<String>, Vec<PreparedBlock>)>,
) -> Result<OpOutput<SessionCreateResponse>, RpcError> {
    limits.check_sessions(store.sessions.len())?;
    limits.check_windows(0, req.initial_windows.len())?;
    let total_new_blocks: usize = prepared_windows.iter().map(|(_, b)| b.len()).sum();
    limits.check_blocks(store.blocks.len() + held_blocks, total_new_blocks)?;

    let auto_label = pick_auto_session_label(store);
    let label = match req.label.as_deref() {
        Some(raw) => {
            let clean = validate_entity_label(raw)?;
            if clean.is_empty() {
                auto_label.clone()
            } else {
                clean
            }
        }
        None => auto_label.clone(),
    };

    let mut windows = Vec::with_capacity(req.initial_windows.len());
    let mut created_windows = Vec::with_capacity(req.initial_windows.len());
    let mut new_entities = Vec::with_capacity(total_new_blocks);
    let mut active_window_id = None;
    let mut revision = 0u64;

    for (win_spec, (win_label_opt, blocks)) in req
        .initial_windows
        .iter()
        .zip(prepared_windows.into_iter())
    {
        let window_id = blocks
            .first()
            .and_then(|b| b.window_id.clone())
            .unwrap_or_else(mint_window_id);
        limits.check_panes(&window_id, 0, blocks.len())?;
        let block_ids: Vec<BlockId> = blocks.iter().map(|b| b.block_id.clone()).collect();
        let (root, _) = compile_layout_tree(&win_spec.layout, &block_ids)?;
        let first_block = block_ids.first().cloned();
        let wlabel = match win_label_opt.as_deref() {
            Some(raw) => {
                let clean = validate_entity_label(raw)?;
                if clean.is_empty() {
                    default_label("Window", window_id.as_str())
                } else {
                    clean
                }
            }
            None => default_label("Window", window_id.as_str()),
        };
        let layer_id = mint_layer_id();
        let layer = LayerEntity {
            layer_id: layer_id.clone(),
            kind: LayerKind::Tiled,
            bounds: FULL_RECT,
            state: None,
            root: Some(root),
            last_focused_block_id: first_block.clone(),
        };
        windows.push(WindowEntity {
            window_id: window_id.clone(),
            label: wlabel,
            layers: vec![layer],
            focused_block_id: first_block,
            tiled_zoomed_block_id: None,
            zoomed_block_id: None,
            layer_focus_order: vec![layer_id],
        });
        for pb in blocks {
            new_entities.push(pb.into_entity(session_id.clone()));
        }
        revision += 1;
        active_window_id = Some(window_id.clone());
        created_windows.push(CreatedWindow {
            window_id,
            block_ids,
            revision,
        });
    }

    let summary = SessionSummary {
        session_id: session_id.clone(),
        label: label.clone(),
    };
    store.sessions.push(SessionEntity {
        session_id: session_id.clone(),
        label,
        auto_label,
        revision,
        active_window_id,
        windows,
        detached_block_ids: Vec::new(),
    });
    for b in new_entities {
        insert_block_sorted(store, b);
    }

    let events = vec![Event::SessionCreated(SessionCreatedPayload {
        session: summary,
    })];
    Ok(OpOutput::simple(
        SessionCreateResponse {
            session_id,
            initial_windows: created_windows,
        },
        events,
    ))
}

/// `session.destroy`: destroys a session permanently or moves it into a 60s `HeldSession`.
/// Emits ONLY `session_destroyed` (never `block_closed`).
pub fn op_session_destroy(
    store: &mut ObjectModelStore,
    session_id: &SessionId,
    allow_undo: bool,
) -> Result<(OpOutput<()>, Option<HeldSession>), RpcError> {
    let idx = session_idx(store, session_id)?;
    let sess = store.sessions.remove(idx);
    let mut sess_blocks = Vec::new();
    let mut remaining_blocks = Vec::with_capacity(store.blocks.len());
    for b in store.blocks.drain(..) {
        if &b.session_id == session_id {
            sess_blocks.push(b);
        } else {
            remaining_blocks.push(b);
        }
    }
    store.blocks = remaining_blocks;

    let events = vec![Event::SessionDestroyed(SessionRef {
        session_id: session_id.clone(),
    })];

    if allow_undo && !sess.windows.is_empty() {
        let held = HeldSession {
            session_index: idx,
            session: sess,
            blocks: sess_blocks,
        };
        Ok((OpOutput::simple((), events), Some(held)))
    } else {
        let kill_blocks: Vec<BlockId> = sess_blocks.into_iter().map(|b| b.block_id).collect();
        Ok((
            OpOutput {
                value: (),
                events,
                focus_push: None,
                kill_blocks,
            },
            None,
        ))
    }
}

/// `session.move`: reorder a session before `before_session_id` (or at end if `None`).
pub fn op_session_move(
    store: &mut ObjectModelStore,
    req: &SessionMoveRequest,
) -> Result<OpOutput<()>, RpcError> {
    if req.before_session_id.as_ref() == Some(&req.session_id) {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot move a session before itself",
        ));
    }
    let from = session_idx(store, &req.session_id)?;
    if let Some(ref before) = req.before_session_id {
        session_idx(store, before)?;
    }

    let orig_order: Vec<SessionId> = store.sessions.iter().map(|s| s.session_id.clone()).collect();
    let sess = store.sessions.remove(from);
    if let Some(ref before) = req.before_session_id {
        let pos = store
            .sessions
            .iter()
            .position(|s| &s.session_id == before)
            .unwrap();
        store.sessions.insert(pos, sess);
    } else {
        store.sessions.push(sess);
    }
    let new_order: Vec<SessionId> = store.sessions.iter().map(|s| s.session_id.clone()).collect();
    let events = if new_order != orig_order {
        vec![Event::SessionMoved(SessionMovedPayload {
            session_id: req.session_id.clone(),
            before_session_id: req.before_session_id.clone(),
        })]
    } else {
        Vec::new()
    };
    Ok(OpOutput::simple((), events))
}

/// `session.set_label`: rename a session; empty/None restores `auto_label`.
pub fn op_session_set_label(
    store: &mut ObjectModelStore,
    req: &SessionSetLabelRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let idx = session_idx(store, &req.session_id)?;
    let next_label = match req.label.as_deref() {
        Some(raw) => {
            let clean = validate_entity_label(raw)?;
            if clean.is_empty() {
                store.sessions[idx].auto_label.clone()
            } else {
                clean
            }
        }
        None => store.sessions[idx].auto_label.clone(),
    };

    let sess = &mut store.sessions[idx];
    let mut events = Vec::new();
    if sess.label != next_label {
        sess.label = next_label.clone();
        sess.revision += 1;
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionLabelChanged(LabelPayload { label: next_label }),
        ));
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    Ok(OpOutput::simple(
        RevisionResponse {
            revision: sess.revision,
        },
        events,
    ))
}

// ---------------------------------------------------------------------------
// 2. Windows
// ---------------------------------------------------------------------------

/// `session.new_window`: create a new window atomically.
pub fn op_new_window(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    held_blocks: usize,
    req: &NewWindowRequest,
    prepared_blocks: Vec<PreparedBlock>,
) -> Result<OpOutput<NewWindowResponse>, RpcError> {
    let layout = req.resolved_layout().ok_or_else(|| {
        RpcError::new(ErrorCode::BadRequest, "session.new_window requires layout")
    })?;
    let sidx = session_idx(store, &req.session_id)?;
    limits.check_windows(store.sessions[sidx].windows.len(), 1)?;
    limits.check_blocks(store.blocks.len() + held_blocks, prepared_blocks.len())?;

    let window_id = prepared_blocks
        .first()
        .and_then(|b| b.window_id.clone())
        .unwrap_or_else(mint_window_id);
    limits.check_panes(&window_id, 0, prepared_blocks.len())?;

    let block_ids: Vec<BlockId> = prepared_blocks.iter().map(|b| b.block_id.clone()).collect();
    let (root, _) = compile_layout_tree(&layout, &block_ids)?;
    let first_block = block_ids.first().cloned();
    let wlabel = match req.window_label.as_deref() {
        Some(raw) => {
            let clean = validate_entity_label(raw)?;
            if clean.is_empty() {
                default_label("Window", window_id.as_str())
            } else {
                clean
            }
        }
        None => default_label("Window", window_id.as_str()),
    };

    let layer_id = mint_layer_id();
    let window = WindowEntity {
        window_id: window_id.clone(),
        label: wlabel.clone(),
        layers: vec![LayerEntity {
            layer_id: layer_id.clone(),
            kind: LayerKind::Tiled,
            bounds: FULL_RECT,
            state: None,
            root: Some(root),
            last_focused_block_id: first_block.clone(),
        }],
        focused_block_id: first_block,
        tiled_zoomed_block_id: None,
        zoomed_block_id: None,
        layer_focus_order: vec![layer_id],
    };

    for pb in prepared_blocks {
        insert_block_sorted(store, pb.into_entity(req.session_id.clone()));
    }

    let sess = &mut store.sessions[sidx];
    let prev_focus = active_focus_place(sess);
    let prev_active = sess.active_window_id.clone();
    let should_activate = req.focus.unwrap_or(true) || prev_active.is_none();
    sess.windows.push(window);
    if should_activate {
        sess.active_window_id = Some(window_id.clone());
    }
    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    // Exact creation event order: block_created -> window_created -> active_window_changed -> session_view_changed
    let mut events = Vec::with_capacity(block_ids.len() + 3);
    for bid in &block_ids {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::BlockCreated(BlockRef {
                block_id: bid.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &req.session_id,
        SessionEvent::WindowCreated(WindowLabelPayload {
            window_id: window_id.clone(),
            label: wlabel,
        }),
    ));
    if active_changed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: sess.active_window_id.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    Ok(OpOutput {
        value: NewWindowResponse {
            window_id,
            block_ids,
            revision: rev,
        },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// `session.close_window`: close a window permanently or hold it for undo.
pub fn op_close_window(
    store: &mut ObjectModelStore,
    req: &CloseWindowRequest,
    allow_undo: bool,
) -> Result<(OpOutput<RevisionResponse>, Option<HeldWindow>), RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    let target_wid = match req.window_id {
        Some(ref wid) => wid.clone(),
        None => store.sessions[sidx]
            .active_window_id
            .clone()
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?,
    };
    let widx = store.sessions[sidx]
        .windows
        .iter()
        .position(|w| w.window_id == target_wid)
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no window {target_wid}")))?;

    let prev_focus = active_focus_place(&store.sessions[sidx]);
    let prev_active = store.sessions[sidx].active_window_id.clone();

    let window = store.sessions[sidx].windows.remove(widx);
    let win_block_ids: Vec<BlockId> = window.block_ids().into_iter().cloned().collect();
    let win_block_set: BTreeSet<BlockId> = win_block_ids.iter().cloned().collect();

    let mut removed_entities = Vec::with_capacity(win_block_ids.len());
    let mut keep_entities = Vec::with_capacity(store.blocks.len());
    for b in store.blocks.drain(..) {
        if win_block_set.contains(&b.block_id) {
            removed_entities.push(b);
        } else {
            keep_entities.push(b);
        }
    }
    store.blocks = keep_entities;

    let sess = &mut store.sessions[sidx];
    if sess.active_window_id.as_ref() == Some(&target_wid) {
        sess.active_window_id = sess
            .windows
            .get(widx)
            .or_else(|| sess.windows.last())
            .map(|w| w.window_id.clone());
    }
    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    let mut events = Vec::new();
    events.push(sess_event(
        &req.session_id,
        SessionEvent::WindowClosed(WindowRef {
            window_id: target_wid,
        }),
    ));
    if !allow_undo {
        for bid in &win_block_ids {
            events.push(sess_event(
                &req.session_id,
                SessionEvent::BlockClosed(BlockRef {
                    block_id: bid.clone(),
                }),
            ));
        }
    }
    if active_changed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: sess.active_window_id.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    if allow_undo {
        let held = HeldWindow {
            session_id: req.session_id.clone(),
            window_index: widx,
            window,
            blocks: removed_entities,
        };
        Ok((
            OpOutput {
                value: RevisionResponse { revision: rev },
                events,
                focus_push,
                kill_blocks: Vec::new(),
            },
            Some(held),
        ))
    } else {
        Ok((
            OpOutput {
                value: RevisionResponse { revision: rev },
                events,
                focus_push,
                kill_blocks: win_block_ids,
            },
            None,
        ))
    }
}

/// `session.focus_window`: make `window_id` the session's active window.
pub fn op_focus_window(
    store: &mut ObjectModelStore,
    req: &FocusWindowRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    if !store.sessions[sidx]
        .windows
        .iter()
        .any(|w| w.window_id == req.window_id)
    {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("no window {}", req.window_id),
        ));
    }
    let sess = &mut store.sessions[sidx];
    let prev_focus = active_focus_place(sess);
    let mut events = Vec::new();
    if sess.active_window_id.as_ref() != Some(&req.window_id) {
        sess.active_window_id = Some(req.window_id.clone());
        sess.revision += 1;
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: Some(req.window_id.clone()),
            }),
        ));
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };
    Ok(OpOutput {
        value: RevisionResponse {
            revision: sess.revision,
        },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// `session.focus_next_window` / `session.focus_previous_window`.
pub fn op_focus_step_window(
    store: &mut ObjectModelStore,
    req: &WrapRequest,
    forward: bool,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    if sess.windows.is_empty() {
        return Err(RpcError::new(ErrorCode::Conflict, "session has no windows"));
    }
    let wrap = req.wrap.unwrap_or(false);
    let cur = sess
        .active_window_id
        .as_ref()
        .and_then(|aid| sess.windows.iter().position(|w| &w.window_id == aid))
        .unwrap_or(0);
    let len = sess.windows.len();
    let next_idx = if forward {
        if cur + 1 < len {
            cur + 1
        } else if wrap {
            0
        } else {
            cur
        }
    } else if cur > 0 {
        cur - 1
    } else if wrap {
        len - 1
    } else {
        cur
    };

    let target_wid = sess.windows[next_idx].window_id.clone();
    let prev_focus = active_focus_place(sess);
    let mut events = Vec::new();
    if sess.active_window_id.as_ref() != Some(&target_wid) {
        sess.active_window_id = Some(target_wid.clone());
        sess.revision += 1;
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: Some(target_wid),
            }),
        ));
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };
    Ok(OpOutput {
        value: RevisionResponse {
            revision: sess.revision,
        },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// `session.move_window`: reorder windows without changing focus.
pub fn op_move_window(
    store: &mut ObjectModelStore,
    req: &MoveWindowRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    if req.before_window_id.as_ref() == Some(&req.window_id) {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot move a window before itself",
        ));
    }
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let from = sess
        .windows
        .iter()
        .position(|w| w.window_id == req.window_id)
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no window {}", req.window_id)))?;
    if let Some(ref bwid) = req.before_window_id {
        if !sess.windows.iter().any(|w| &w.window_id == bwid) {
            return Err(RpcError::new(ErrorCode::NotFound, format!("no window {bwid}")));
        }
    }
    let orig: Vec<WindowId> = sess.windows.iter().map(|w| w.window_id.clone()).collect();
    let w = sess.windows.remove(from);
    if let Some(ref bwid) = req.before_window_id {
        let pos = sess.windows.iter().position(|w| &w.window_id == bwid).unwrap();
        sess.windows.insert(pos, w);
    } else {
        sess.windows.push(w);
    }
    let next: Vec<WindowId> = sess.windows.iter().map(|w| w.window_id.clone()).collect();
    let mut events = Vec::new();
    if next != orig {
        sess.revision += 1;
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    Ok(OpOutput::simple(
        RevisionResponse {
            revision: sess.revision,
        },
        events,
    ))
}

/// `session.set_window_label`: rename window; empty/None restores `Window <8hex>`.
pub fn op_set_window_label(
    store: &mut ObjectModelStore,
    req: &SetWindowLabelRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let w = sess
        .windows
        .iter_mut()
        .find(|w| w.window_id == req.window_id)
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no window {}", req.window_id)))?;

    let next_label = match req.label.as_deref() {
        Some(raw) => {
            let clean = validate_entity_label(raw)?;
            if clean.is_empty() {
                default_label("Window", req.window_id.as_str())
            } else {
                clean
            }
        }
        None => default_label("Window", req.window_id.as_str()),
    };

    let mut events = Vec::new();
    if w.label != next_label {
        w.label = next_label.clone();
        sess.revision += 1;
        events.push(sess_event(
            &req.session_id,
            SessionEvent::WindowLabelChanged(WindowLabelPayload {
                window_id: req.window_id.clone(),
                label: next_label,
            }),
        ));
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    Ok(OpOutput::simple(
        RevisionResponse {
            revision: sess.revision,
        },
        events,
    ))
}

/// `session.transfer_window`: move a window and its blocks to another session, keeping all IDs.
pub fn op_transfer_window(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    req: &TransferWindowRequest,
) -> Result<(OpOutput<TransferWindowResponse>, Vec<BlockId>), RpcError> {
    if req.session_id == req.to_session_id {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot transfer a window to its own session",
        ));
    }
    let src_idx = session_idx(store, &req.session_id)?;
    let dst_idx = session_idx(store, &req.to_session_id)?;

    let widx = store.sessions[src_idx]
        .windows
        .iter()
        .position(|w| w.window_id == req.window_id)
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no window {}", req.window_id)))?;

    let dst_insert_pos = if let Some(ref bwid) = req.before_window_id {
        let p = store.sessions[dst_idx]
            .windows
            .iter()
            .position(|w| &w.window_id == bwid)
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no window {bwid}")))?;
        Some(p)
    } else {
        None
    };

    limits.check_windows(store.sessions[dst_idx].windows.len(), 1)?;

    // Mutate source session
    let src_prev_active = store.sessions[src_idx].active_window_id.clone();
    let window = store.sessions[src_idx].windows.remove(widx);
    let win_label = window.label.clone();
    let moved_blocks: Vec<BlockId> = window.block_ids().into_iter().cloned().collect();
    if store.sessions[src_idx].active_window_id.as_ref() == Some(&req.window_id) {
        let s = &mut store.sessions[src_idx];
        s.active_window_id = s
            .windows
            .get(widx)
            .or_else(|| s.windows.last())
            .map(|w| w.window_id.clone());
    }
    store.sessions[src_idx].revision += 1;
    let src_rev = store.sessions[src_idx].revision;
    let src_active_after = store.sessions[src_idx].active_window_id.clone();
    let src_active_changed = src_active_after != src_prev_active;

    // Re-parent BlockEntity.session_id
    let moved_set: BTreeSet<&BlockId> = moved_blocks.iter().collect();
    for b in &mut store.blocks {
        if moved_set.contains(&b.block_id) {
            b.session_id = req.to_session_id.clone();
        }
    }

    // Mutate destination session
    let dst_prev_focus = active_focus_place(&store.sessions[dst_idx]);
    let dst_prev_active = store.sessions[dst_idx].active_window_id.clone();
    let should_activate = req.focus.unwrap_or(false) || dst_prev_active.is_none();
    match dst_insert_pos {
        Some(p) => store.sessions[dst_idx].windows.insert(p, window),
        None => store.sessions[dst_idx].windows.push(window),
    }
    if should_activate {
        store.sessions[dst_idx].active_window_id = Some(req.window_id.clone());
    }
    store.sessions[dst_idx].revision += 1;
    let dst_rev = store.sessions[dst_idx].revision;
    let dst_active_after = store.sessions[dst_idx].active_window_id.clone();
    let dst_active_changed = dst_active_after != dst_prev_active;
    let dst_new_focus = active_focus_place(&store.sessions[dst_idx]);
    let focus_push = if req.focus.unwrap_or(false) && dst_new_focus != dst_prev_focus {
        dst_new_focus
    } else {
        None
    };

    // Source events: window_closed -> block_closed* -> active_window_changed? -> session_view_changed
    let mut events = Vec::new();
    events.push(sess_event(
        &req.session_id,
        SessionEvent::WindowClosed(WindowRef {
            window_id: req.window_id.clone(),
        }),
    ));
    for bid in &moved_blocks {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::BlockClosed(BlockRef {
                block_id: bid.clone(),
            }),
        ));
    }
    if src_active_changed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: src_active_after,
            }),
        ));
    }
    events.push(sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: src_rev }),
    ));

    // Dest events: block_created* -> window_created -> active_window_changed? -> session_view_changed
    for bid in &moved_blocks {
        events.push(sess_event(
            &req.to_session_id,
            SessionEvent::BlockCreated(BlockRef {
                block_id: bid.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &req.to_session_id,
        SessionEvent::WindowCreated(WindowLabelPayload {
            window_id: req.window_id.clone(),
            label: win_label,
        }),
    ));
    if dst_active_changed {
        events.push(sess_event(
            &req.to_session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: dst_active_after,
            }),
        ));
    }
    events.push(sess_event(
        &req.to_session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: dst_rev }),
    ));

    Ok((
        OpOutput {
            value: TransferWindowResponse {
                revision: src_rev,
                to_revision: dst_rev,
            },
            events,
            focus_push,
            kill_blocks: Vec::new(),
        },
        moved_blocks,
    ))
}

// ---------------------------------------------------------------------------
// 3. Splits, Blocks & Panes
// ---------------------------------------------------------------------------

/// Pre-validate `session.new_split` anchor & limits before spawning PTYs.
pub fn validate_new_split_anchor(
    store: &ObjectModelStore,
    limits: &ServerLimits,
    held_blocks: usize,
    req: &NewSplitRequest,
    new_block_count: usize,
) -> Result<(WindowId, usize, AnyId), RpcError> {
    if req.anchor_id.is_some() && req.window_id.is_some() {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "specify at most one of anchor_id and window_id",
        ));
    }
    if let Some(r) = req.ratio {
        if !ratio_is_valid(r) {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!("split ratio {r} must be strictly between 0 and 1"),
            ));
        }
    }
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &store.sessions[sidx];

    let (widx, anchor_str) = if let Some(ref aid) = req.anchor_id {
        let mut found = None;
        for (wi, w) in sess.windows.iter().enumerate() {
            if w.layers
                .iter()
                .any(|l| l.root.as_ref().is_some_and(|r| tree_contains_anchor(r, aid.0.as_str())))
            {
                found = Some((wi, aid.0.clone()));
                break;
            }
        }
        found.ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("anchor {} not found", aid.0)))?
    } else {
        let wi = if let Some(ref wid) = req.window_id {
            sess.windows
                .iter()
                .position(|w| &w.window_id == wid)
                .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no window {wid}")))?
        } else {
            let active = sess
                .active_window_id
                .as_ref()
                .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?;
            sess.windows
                .iter()
                .position(|w| &w.window_id == active)
                .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?
        };
        let focused = sess.windows[wi]
            .focused_block_id
            .as_ref()
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "window has no focused block"))?;
        (wi, focused.0.clone())
    };

    let w = &sess.windows[widx];
    limits.check_panes(&w.window_id, w.block_ids().len(), new_block_count)?;
    limits.check_blocks(store.blocks.len() + held_blocks, new_block_count)?;
    Ok((w.window_id.clone(), widx, AnyId(anchor_str)))
}

/// `session.new_split`: insert a new layout beside an anchor block or split.
pub fn op_new_split(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    held_blocks: usize,
    req: &NewSplitRequest,
    prepared_blocks: Vec<PreparedBlock>,
) -> Result<OpOutput<NewSplitResponse>, RpcError> {
    let (target_wid, widx, anchor_id) =
        validate_new_split_anchor(store, limits, held_blocks, req, prepared_blocks.len())?;

    let layout = req.resolved_layout().ok_or_else(|| {
        RpcError::new(ErrorCode::BadRequest, "session.new_split requires layout")
    })?;
    let ratio = req.ratio.unwrap_or(0.5);
    let block_ids: Vec<BlockId> = prepared_blocks.iter().map(|b| b.block_id.clone()).collect();
    let (new_subtree, inner_splits) = compile_layout_tree(&layout, &block_ids)?;
    let outer_split_id = mint_split_id();
    let mut split_ids = Vec::with_capacity(1 + inner_splits.len());
    split_ids.push(outer_split_id.clone());
    split_ids.extend(inner_splits);

    let sidx = session_idx(store, &req.session_id)?;
    let prev_focus = active_focus_place(&store.sessions[sidx]);
    let prev_active = store.sessions[sidx].active_window_id.clone();

    let mut replaced = false;
    {
        let w = &mut store.sessions[sidx].windows[widx];
        for l in &mut w.layers {
            if let Some(root) = l.root.take() {
                let (updated, found) = split_node_at_anchor(
                    root,
                    anchor_id.0.as_str(),
                    new_subtree.clone(),
                    outer_split_id.clone(),
                    req.direction,
                    req.side,
                    ratio,
                );
                l.root = Some(updated);
                if found {
                    if l.state == Some(LayerState::Minimized) && req.focus.unwrap_or(true) {
                        l.state = None;
                    }
                    replaced = true;
                    break;
                }
            }
        }
    }
    if !replaced {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("anchor {} not found", anchor_id.0),
        ));
    }

    for pb in prepared_blocks {
        insert_block_sorted(store, pb.into_entity(req.session_id.clone()));
    }

    let sess = &mut store.sessions[sidx];
    if req.focus.unwrap_or(true) {
        if let Some(first) = block_ids.first() {
            set_window_focus(&mut sess.windows[widx], first);
        }
        sess.active_window_id = Some(target_wid);
    }
    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    let mut events = Vec::with_capacity(block_ids.len() + 2);
    for bid in &block_ids {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::BlockCreated(BlockRef {
                block_id: bid.clone(),
            }),
        ));
    }
    if active_changed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: sess.active_window_id.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    Ok(OpOutput {
        value: NewSplitResponse {
            anchor_id,
            block_ids,
            split_ids,
            revision: rev,
        },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// `session.new_block`: create a detached block (does NOT raise revision; emits only `block_created`).
pub fn op_new_block(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    held_blocks: usize,
    session_id: &SessionId,
    prepared: PreparedBlock,
) -> Result<OpOutput<NewBlockResponse>, RpcError> {
    let sidx = session_idx(store, session_id)?;
    limits.check_blocks(store.blocks.len() + held_blocks, 1)?;
    let block_id = prepared.block_id.clone();
    insert_block_sorted(store, prepared.into_entity(session_id.clone()));
    let sess = &mut store.sessions[sidx];
    insert_detached_sorted(sess, block_id.clone());
    let rev = sess.revision;
    let events = vec![sess_event(
        session_id,
        SessionEvent::BlockCreated(BlockRef {
            block_id: block_id.clone(),
        }),
    )];
    Ok(OpOutput::simple(
        NewBlockResponse {
            block_id,
            revision: rev,
        },
        events,
    ))
}

/// `session.detach_block`: move a placed block into the session's detached set (idempotent).
pub fn op_detach_block(
    store: &mut ObjectModelStore,
    session_id: &SessionId,
    block_id: &BlockId,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let sidx = session_idx(store, session_id)?;
    let exists_in_session = store
        .block(block_id)
        .is_some_and(|b| &b.session_id == session_id);
    if !exists_in_session {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("no block {block_id} in session {session_id}"),
        ));
    }
    let sess = &mut store.sessions[sidx];
    if sess.detached_block_ids.contains(block_id) {
        return Ok(OpOutput::simple(
            RevisionResponse {
                revision: sess.revision,
            },
            Vec::new(),
        ));
    }

    let prev_focus = active_focus_place(sess);
    let prev_active = sess.active_window_id.clone();
    let widx = sess
        .windows
        .iter()
        .position(|w| w.block_ids().contains(&block_id))
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("block {block_id} not placed")))?;

    let wid = sess.windows[widx].window_id.clone();
    for l in &mut sess.windows[widx].layers {
        if let Some(root) = l.root.take() {
            let (nr, _) = remove_leaf_tracking_split(root, block_id);
            l.root = nr;
        }
    }
    let window_closed = sess.windows[widx].block_ids().is_empty();
    if window_closed {
        sess.windows.remove(widx);
        if sess.active_window_id.as_ref() == Some(&wid) {
            sess.active_window_id = sess
                .windows
                .get(widx)
                .or_else(|| sess.windows.last())
                .map(|w| w.window_id.clone());
        }
    } else {
        repair_window_focus(&mut sess.windows[widx]);
    }
    insert_detached_sorted(sess, block_id.clone());
    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    let mut events = Vec::new();
    if window_closed {
        events.push(sess_event(
            session_id,
            SessionEvent::WindowClosed(WindowRef { window_id: wid }),
        ));
    }
    if active_changed {
        events.push(sess_event(
            session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: sess.active_window_id.clone(),
            }),
        ));
    }
    events.push(sess_event(
        session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    Ok(OpOutput {
        value: RevisionResponse { revision: rev },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// `session.move_block`: move a placed or detached block beside `anchor_block_id`.
pub fn op_move_block(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    req: &MoveBlockRequest,
) -> Result<(OpOutput<MoveBlockResponse>, bool), RpcError> {
    if req.block_id == req.anchor_block_id {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot move a block beside itself",
        ));
    }
    let ratio = req.ratio.unwrap_or(0.5);
    if !ratio_is_valid(ratio) {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            format!("split ratio {ratio} must be strictly between 0 and 1"),
        ));
    }
    let direction = req.direction.unwrap_or(SplitDirection::Horizontal);
    let side = req.side.unwrap_or(Side::After);

    let sidx = session_idx(store, &req.session_id)?;
    if !store
        .block(&req.block_id)
        .is_some_and(|b| b.session_id == req.session_id)
    {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("no block {} in session {}", req.block_id, req.session_id),
        ));
    }
    let sess = &mut store.sessions[sidx];
    let dst_widx = sess
        .windows
        .iter()
        .position(|w| w.block_ids().contains(&&req.anchor_block_id))
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("anchor block {} is not placed", req.anchor_block_id),
            )
        })?;
    let dst_wid = sess.windows[dst_widx].window_id.clone();

    let was_detached = sess.detached_block_ids.contains(&req.block_id);
    let src_widx = if was_detached {
        None
    } else {
        sess.windows
            .iter()
            .position(|w| w.block_ids().contains(&&req.block_id))
    };

    if src_widx != Some(dst_widx) {
        limits.check_panes(&dst_wid, sess.windows[dst_widx].block_ids().len(), 1)?;
    }

    let prev_focus = active_focus_place(sess);
    let prev_active = sess.active_window_id.clone();

    let mut removed_split_id = None;
    let mut closed_window_id = None;
    if was_detached {
        sess.detached_block_ids.retain(|id| id != &req.block_id);
    } else if let Some(swi) = src_widx {
        let swid = sess.windows[swi].window_id.clone();
        for l in &mut sess.windows[swi].layers {
            if let Some(root) = l.root.take() {
                let (nr, rem) = remove_leaf_tracking_split(root, &req.block_id);
                l.root = nr;
                if rem.is_some() {
                    removed_split_id = rem;
                }
            }
        }
        if sess.windows[swi].block_ids().is_empty() {
            sess.windows.remove(swi);
            closed_window_id = Some(swid.clone());
            if sess.active_window_id.as_ref() == Some(&swid) {
                sess.active_window_id = sess
                    .windows
                    .get(swi)
                    .or_else(|| sess.windows.last())
                    .map(|w| w.window_id.clone());
            }
        } else {
            repair_window_focus(&mut sess.windows[swi]);
        }
    }

    // Re-locate destination window index in case removing an empty source window shifted it.
    let final_dst_widx = sess
        .windows
        .iter()
        .position(|w| w.window_id == dst_wid)
        .ok_or_else(|| RpcError::new(ErrorCode::Internal, "destination window vanished"))?;

    let created_split_id = mint_split_id();
    let leaf = TreeNode::Block {
        block_id: req.block_id.clone(),
    };
    let mut inserted = false;
    for l in &mut sess.windows[final_dst_widx].layers {
        if let Some(root) = l.root.take() {
            let (nr, found) = split_node_at_anchor(
                root,
                req.anchor_block_id.as_str(),
                leaf.clone(),
                created_split_id.clone(),
                direction,
                side,
                ratio,
            );
            l.root = Some(nr);
            if found {
                inserted = true;
                break;
            }
        }
    }
    if !inserted {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("anchor block {} vanished", req.anchor_block_id),
        ));
    }
    repair_window_focus(&mut sess.windows[final_dst_widx]);

    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    let mut events = Vec::new();
    if let Some(cwid) = closed_window_id {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::WindowClosed(WindowRef { window_id: cwid }),
        ));
    }
    if active_changed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: sess.active_window_id.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    Ok((
        OpOutput {
            value: MoveBlockResponse {
                created_split_id,
                removed_split_id,
                revision: rev,
            },
            events,
            focus_push,
            kill_blocks: Vec::new(),
        },
        was_detached,
    ))
}

/// `session.swap_blocks`: swap two placed blocks in place while preserving every split ID.
pub fn op_swap_blocks(
    store: &mut ObjectModelStore,
    req: &SwapBlocksRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    if req.block_id == req.other_block_id {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot swap a block with itself",
        ));
    }
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let w1 = sess
        .windows
        .iter()
        .position(|w| w.block_ids().contains(&&req.block_id))
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("block {} is not placed in session", req.block_id),
            )
        })?;
    let w2 = sess
        .windows
        .iter()
        .position(|w| w.block_ids().contains(&&req.other_block_id))
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("block {} is not placed in session", req.other_block_id),
            )
        })?;

    if w1 == w2 {
        let w = &mut sess.windows[w1];
        for l in &mut w.layers {
            if let Some(ref mut root) = l.root {
                swap_two_leaves_in_tree(root, &req.block_id, &req.other_block_id);
            }
            if l.last_focused_block_id.as_ref() == Some(&req.block_id) {
                l.last_focused_block_id = Some(req.other_block_id.clone());
            } else if l.last_focused_block_id.as_ref() == Some(&req.other_block_id) {
                l.last_focused_block_id = Some(req.block_id.clone());
            }
        }
        repair_window_focus(w);
    } else {
        // Different windows: replace each block in its window with the other.
        for (wi, from, to) in [
            (w1, &req.block_id, &req.other_block_id),
            (w2, &req.other_block_id, &req.block_id),
        ] {
            let w = &mut sess.windows[wi];
            for l in &mut w.layers {
                if let Some(ref mut root) = l.root {
                    replace_leaf_id(root, from, to);
                }
                if l.last_focused_block_id.as_ref() == Some(from) {
                    l.last_focused_block_id = Some(to.clone());
                }
            }
            if w.focused_block_id.as_ref() == Some(from) {
                w.focused_block_id = Some(to.clone());
            }
            if w.tiled_zoomed_block_id.as_ref() == Some(from) {
                w.tiled_zoomed_block_id = Some(to.clone());
            }
            if w.zoomed_block_id.as_ref() == Some(from) {
                w.zoomed_block_id = Some(to.clone());
            }
            repair_window_focus(w);
        }
    }

    sess.revision += 1;
    let rev = sess.revision;
    let events = vec![sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    )];
    Ok(OpOutput::simple(RevisionResponse { revision: rev }, events))
}

/// `session.resize_pane`: set absolute ratio on the innermost split matching direction & sides.
/// Always raises the revision (per Rex contract).
pub fn op_resize_pane(
    store: &mut ObjectModelStore,
    req: &ResizePaneRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    if req.before_block_id == req.after_block_id {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "before_block_id and after_block_id must differ",
        ));
    }
    if !ratio_is_valid(req.ratio) {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            format!("split ratio {} must be strictly between 0 and 1", req.ratio),
        ));
    }
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    if !sess
        .windows
        .iter()
        .any(|w| w.block_ids().contains(&&req.before_block_id))
    {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("block {} not placed", req.before_block_id),
        ));
    }
    if !sess
        .windows
        .iter()
        .any(|w| w.block_ids().contains(&&req.after_block_id))
    {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("block {} not placed", req.after_block_id),
        ));
    }

    let mut matched = false;
    for w in &mut sess.windows {
        for l in &mut w.layers {
            if let Some(ref mut root) = l.root {
                if resize_innermost_split(
                    root,
                    req.direction,
                    &req.before_block_id,
                    &req.after_block_id,
                    req.ratio,
                ) {
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            break;
        }
    }
    if !matched {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "no matching split separates before_block_id and after_block_id in that direction",
        ));
    }

    sess.revision += 1;
    let rev = sess.revision;
    let events = vec![sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    )];
    Ok(OpOutput::simple(RevisionResponse { revision: rev }, events))
}

/// `session.zoom_block`: zoom/unzoom/toggle a placed block.
pub fn op_zoom_block(
    store: &mut ObjectModelStore,
    req: &ZoomBlockRequest,
) -> Result<OpOutput<ZoomBlockResponse>, RpcError> {
    if req.block_id.is_some() && req.window_id.is_some() {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "specify at most one of block_id and window_id",
        ));
    }
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];

    let (widx, target_bid) = if let Some(ref bid) = req.block_id {
        let wi = sess
            .windows
            .iter()
            .position(|w| w.block_ids().contains(&bid))
            .ok_or_else(|| {
                RpcError::new(ErrorCode::NotFound, format!("block {bid} not placed"))
            })?;
        (wi, bid.clone())
    } else if let Some(ref wid) = req.window_id {
        let wi = sess
            .windows
            .iter()
            .position(|w| &w.window_id == wid)
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no window {wid}")))?;
        let bid = sess.windows[wi]
            .focused_block_id
            .clone()
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "window has no focused block"))?;
        (wi, bid)
    } else {
        let active = sess
            .active_window_id
            .as_ref()
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?;
        let wi = sess
            .windows
            .iter()
            .position(|w| &w.window_id == active)
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?;
        let bid = sess.windows[wi]
            .focused_block_id
            .clone()
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "window has no focused block"))?;
        (wi, bid)
    };

    let prev_focus = active_focus_place(sess);
    let prev_active = sess.active_window_id.clone();
    let w = &mut sess.windows[widx];
    let prev_state = (
        w.focused_block_id.clone(),
        w.zoomed_block_id.clone(),
        w.tiled_zoomed_block_id.clone(),
    );

    // Ensure the block's layer is visible if minimized.
    let layer_kind = {
        let l = w
            .layers
            .iter_mut()
            .find(|l| l.root.as_ref().is_some_and(|r| r.contains_block(&target_bid)))
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, "block layer missing"))?;
        if l.state == Some(LayerState::Minimized) {
            l.state = None;
        }
        l.kind
    };

    let currently_zoomed = w.zoomed_block_id.as_ref() == Some(&target_bid)
        || (layer_kind == LayerKind::Tiled && w.tiled_zoomed_block_id.as_ref() == Some(&target_bid));
    let want_zoom = req.zoom.unwrap_or(!currently_zoomed);

    if want_zoom {
        set_window_focus(w, &target_bid);
        w.zoomed_block_id = Some(target_bid.clone());
        if layer_kind == LayerKind::Tiled {
            w.tiled_zoomed_block_id = Some(target_bid.clone());
        }
    } else {
        if w.zoomed_block_id.as_ref() == Some(&target_bid) {
            w.zoomed_block_id = None;
        }
        if w.tiled_zoomed_block_id.as_ref() == Some(&target_bid) {
            w.tiled_zoomed_block_id = None;
        }
    }

    let changed_in_window = (
        w.focused_block_id.clone(),
        w.zoomed_block_id.clone(),
        w.tiled_zoomed_block_id.clone(),
    ) != prev_state;
    let wid = w.window_id.clone();
    if want_zoom {
        sess.active_window_id = Some(wid);
    }
    let active_changed = sess.active_window_id != prev_active;

    let mut events = Vec::new();
    if changed_in_window || active_changed {
        sess.revision += 1;
        if active_changed {
            events.push(sess_event(
                &req.session_id,
                SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                    window_id: sess.active_window_id.clone(),
                }),
            ));
        }
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    Ok(OpOutput {
        value: ZoomBlockResponse {
            block_id: target_bid,
            zoomed: want_zoom,
            revision: sess.revision,
        },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// `session.set_block_label`: rename block; empty/None restores `Block <8hex>`.
/// Detached block relabel sends NO event and keeps revision unchanged!
/// Returns `(output, is_detached)`.
pub fn op_set_block_label(
    store: &mut ObjectModelStore,
    req: &SetBlockLabelRequest,
) -> Result<(OpOutput<RevisionResponse>, bool), RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    let bidx = store
        .blocks
        .iter()
        .position(|b| b.block_id == req.block_id && b.session_id == req.session_id)
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("no block {} in session {}", req.block_id, req.session_id),
            )
        })?;

    let next_label = match req.label.as_deref() {
        Some(raw) => {
            let clean = validate_entity_label(raw)?;
            if clean.is_empty() {
                default_label("Block", req.block_id.as_str())
            } else {
                clean
            }
        }
        None => default_label("Block", req.block_id.as_str()),
    };

    let is_detached = store.sessions[sidx].detached_block_ids.contains(&req.block_id);
    let changed = store.blocks[bidx].label != next_label;
    store.blocks[bidx].label = next_label;

    let sess = &mut store.sessions[sidx];
    let mut events = Vec::new();
    if !is_detached && changed {
        sess.revision += 1;
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    Ok((
        OpOutput::simple(
            RevisionResponse {
                revision: sess.revision,
            },
            events,
        ),
        is_detached,
    ))
}

/// `session.set_block_config`: update (replace or shallow-merge) a block's polymorphic `panel_config`.
/// Emits `block_config_changed` (and `session_view_changed` with incremented revision for placed blocks).
/// Returns `(output, is_detached)`.
pub fn op_set_block_config(
    store: &mut ObjectModelStore,
    req: &SetBlockConfigRequest,
) -> Result<(OpOutput<RevisionResponse>, bool), RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    let bidx = store
        .blocks
        .iter()
        .position(|b| b.block_id == req.block_id && b.session_id == req.session_id)
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("no block {} in session {}", req.block_id, req.session_id),
            )
        })?;

    let merge = req.merge.unwrap_or(false);
    let next_config = if merge {
        let patch = match req.panel_config.as_ref() {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Object(m)) => Some(m),
            Some(_) => {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "panel_config must be a JSON object or null",
                ));
            }
        };
        let mut base = store.blocks[bidx]
            .panel_config
            .as_ref()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        if let Some(patch_map) = patch {
            for (k, v) in patch_map {
                if v.is_null() {
                    base.remove(k);
                } else {
                    base.insert(k.clone(), v.clone());
                }
            }
        }
        let candidate = (!base.is_empty()).then_some(serde_json::Value::Object(base));
        validate_panel_config(candidate.as_ref())
            .map_err(|msg| RpcError::new(ErrorCode::BadRequest, msg))?
    } else {
        validate_panel_config(req.panel_config.as_ref())
            .map_err(|msg| RpcError::new(ErrorCode::BadRequest, msg))?
    };

    let is_detached = store.sessions[sidx].detached_block_ids.contains(&req.block_id);
    let changed = store.blocks[bidx].panel_config != next_config;
    store.blocks[bidx].panel_config = next_config.clone();

    let sess = &mut store.sessions[sidx];
    let mut events = Vec::new();
    if changed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::BlockConfigChanged(BlockConfigChangedPayload {
                block_id: req.block_id.clone(),
                panel_config: next_config,
            }),
        ));
        if !is_detached {
            sess.revision += 1;
            events.push(sess_event(
                &req.session_id,
                SessionEvent::SessionViewChanged(RevisionPayload {
                    revision: sess.revision,
                }),
            ));
        }
    }
    Ok((
        OpOutput::simple(
            RevisionResponse {
                revision: sess.revision,
            },
            events,
        ),
        is_detached,
    ))
}

/// `block.close`: close a block by `block_id` or `window_id` (its focused block).
/// Supports `keep_last` and `undoable` (placed blocks only).
pub fn op_block_close(
    store: &mut ObjectModelStore,
    req: &BlockCloseRequest,
    allow_undo: bool,
) -> Result<(OpOutput<BlockCloseResponse>, Option<HeldBlock>, bool), RpcError> {
    if req.block_id.is_some() == req.window_id.is_some() {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "specify exactly one of block_id and window_id",
        ));
    }
    let sidx = session_idx(store, &req.session_id)?;
    let target_bid = if let Some(ref bid) = req.block_id {
        if !store
            .block(bid)
            .is_some_and(|b| b.session_id == req.session_id)
        {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("no block {bid} in session {}", req.session_id),
            ));
        }
        bid.clone()
    } else {
        let wid = req.window_id.as_ref().unwrap();
        let w = store.sessions[sidx]
            .windows
            .iter()
            .find(|w| &w.window_id == wid)
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no window {wid}")))?;
        w.focused_block_id
            .clone()
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "window has no focused block"))?
    };

    // Check detached case first: always closes immediately (never undoable per Rex spec).
    if store.sessions[sidx].detached_block_ids.contains(&target_bid) {
        store.sessions[sidx]
            .detached_block_ids
            .retain(|id| id != &target_bid);
        store.blocks.retain(|b| b.block_id != target_bid);
        let rev = store.sessions[sidx].revision;
        let events = vec![sess_event(
            &req.session_id,
            SessionEvent::BlockClosed(BlockRef {
                block_id: target_bid.clone(),
            }),
        )];
        return Ok((
            OpOutput {
                value: BlockCloseResponse {
                    block_id: target_bid.clone(),
                    revision: rev,
                },
                events,
                focus_push: None,
                kill_blocks: vec![target_bid],
            },
            None,
            true,
        ));
    }

    // Placed block
    let widx = store.sessions[sidx]
        .windows
        .iter()
        .position(|w| w.block_ids().contains(&&target_bid))
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("block {target_bid} not found")))?;

    if req.keep_last.unwrap_or(false) && store.sessions[sidx].windows[widx].block_ids().len() <= 1 {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot close the last block in a window with keep_last=true",
        ));
    }

    // Capture undo metadata before removing
    let held_meta = if allow_undo {
        let w = &store.sessions[sidx].windows[widx];
        let li = w
            .layers
            .iter()
            .position(|l| l.root.as_ref().is_some_and(|r| r.contains_block(&target_bid)))
            .unwrap();
        let l = &w.layers[li];
        let parent_split = l
            .root
            .as_ref()
            .and_then(|r| find_parent_split_for_undo(r, &target_bid));
        Some((
            w.window_id.clone(),
            w.label.clone(),
            widx,
            l.layer_id.clone(),
            l.kind,
            l.bounds,
            li,
            parent_split,
        ))
    } else {
        None
    };

    let entity_pos = store
        .blocks
        .iter()
        .position(|b| b.block_id == target_bid)
        .unwrap();
    let entity = store.blocks.remove(entity_pos);

    let sess = &mut store.sessions[sidx];
    let prev_focus = active_focus_place(sess);
    let prev_active = sess.active_window_id.clone();
    let wid = sess.windows[widx].window_id.clone();
    for l in &mut sess.windows[widx].layers {
        if let Some(root) = l.root.take() {
            let (nr, _) = remove_leaf_tracking_split(root, &target_bid);
            l.root = nr;
        }
    }
    let window_closed = sess.windows[widx].block_ids().is_empty();
    if window_closed {
        sess.windows.remove(widx);
        if sess.active_window_id.as_ref() == Some(&wid) {
            sess.active_window_id = sess
                .windows
                .get(widx)
                .or_else(|| sess.windows.last())
                .map(|w| w.window_id.clone());
        }
    } else {
        repair_window_focus(&mut sess.windows[widx]);
    }
    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    let mut events = Vec::new();
    if !allow_undo {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::BlockClosed(BlockRef {
                block_id: target_bid.clone(),
            }),
        ));
    }
    if window_closed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::WindowClosed(WindowRef { window_id: wid }),
        ));
    }
    if active_changed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: sess.active_window_id.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    if let Some((window_id, window_label, window_index, layer_id, layer_kind, layer_bounds, layer_stack_index, parent_split)) = held_meta {
        let held = HeldBlock {
            block: entity,
            window_id,
            window_label,
            window_index,
            layer_id,
            layer_kind,
            layer_bounds,
            layer_stack_index,
            parent_split,
        };
        Ok((
            OpOutput {
                value: BlockCloseResponse {
                    block_id: target_bid,
                    revision: rev,
                },
                events,
                focus_push,
                kill_blocks: Vec::new(),
            },
            Some(held),
            false,
        ))
    } else {
        Ok((
            OpOutput {
                value: BlockCloseResponse {
                    block_id: target_bid.clone(),
                    revision: rev,
                },
                events,
                focus_push,
                kill_blocks: vec![target_bid],
            },
            None,
            false,
        ))
    }
}

// ---------------------------------------------------------------------------
// 4. Focus
// ---------------------------------------------------------------------------

/// `session.focus_block`: focus a placed block and make its window active.
pub fn op_focus_block(
    store: &mut ObjectModelStore,
    session_id: &SessionId,
    block_id: &BlockId,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let sidx = session_idx(store, session_id)?;
    let sess = &mut store.sessions[sidx];
    let widx = sess
        .windows
        .iter()
        .position(|w| w.block_ids().contains(&block_id))
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("block {block_id} is not placed in session {session_id}"),
            )
        })?;

    let prev_focus = active_focus_place(sess);
    let prev_active = sess.active_window_id.clone();
    let wid = sess.windows[widx].window_id.clone();

    let w = &mut sess.windows[widx];
    let prev_win_state = (
        w.focused_block_id.clone(),
        w.zoomed_block_id.clone(),
        w.tiled_zoomed_block_id.clone(),
    );
    // If block lives in a minimized floating layer, restore it so Invariant 7 holds.
    let mut restored_layer = false;
    for l in &mut w.layers {
        if l.root.as_ref().is_some_and(|r| r.contains_block(block_id))
            && l.state == Some(LayerState::Minimized)
        {
            l.state = None;
            restored_layer = true;
        }
    }
    set_window_focus(w, block_id);
    let win_changed = restored_layer
        || (
            w.focused_block_id.clone(),
            w.zoomed_block_id.clone(),
            w.tiled_zoomed_block_id.clone(),
        ) != prev_win_state;

    sess.active_window_id = Some(wid);
    let active_changed = sess.active_window_id != prev_active;

    let mut events = Vec::new();
    if win_changed || active_changed {
        sess.revision += 1;
        if active_changed {
            events.push(sess_event(
                session_id,
                SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                    window_id: sess.active_window_id.clone(),
                }),
            ));
        }
        events.push(sess_event(
            session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    Ok(OpOutput {
        value: RevisionResponse {
            revision: sess.revision,
        },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// `session.focus_next_pane` / `session.focus_previous_pane`.
/// Order: tiled layout (`before` before `after`), then non-minimized floating layers back-to-front.
pub fn op_focus_step_pane(
    store: &mut ObjectModelStore,
    req: &WrapRequest,
    forward: bool,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let active_wid = sess
        .active_window_id
        .clone()
        .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?;
    let widx = sess
        .windows
        .iter()
        .position(|w| w.window_id == active_wid)
        .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?;

    let prev_focus = active_focus_place(sess);
    let w = &mut sess.windows[widx];
    let order: Vec<BlockId> = w
        .layers
        .iter()
        .filter(|l| l.state != Some(LayerState::Minimized))
        .flat_map(LayerEntity::block_ids)
        .cloned()
        .collect();
    if order.is_empty() {
        return Err(RpcError::new(ErrorCode::Conflict, "window has no visible panes"));
    }

    let cur = w
        .focused_block_id
        .as_ref()
        .and_then(|fid| order.iter().position(|b| b == fid))
        .unwrap_or(0);
    let wrap = req.wrap.unwrap_or(false);
    let len = order.len();
    let next = if forward {
        if cur + 1 < len {
            cur + 1
        } else if wrap {
            0
        } else {
            cur
        }
    } else if cur > 0 {
        cur - 1
    } else if wrap {
        len - 1
    } else {
        cur
    };

    let target = order[next].clone();
    let mut events = Vec::new();
    if w.focused_block_id.as_ref() != Some(&target) {
        set_window_focus(w, &target);
        sess.revision += 1;
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    Ok(OpOutput {
        value: RevisionResponse {
            revision: sess.revision,
        },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// `session.focus_direction`: spatial navigation across tiled + non-minimized floating layers;
/// ties go to the frontmost layer; `wrap` defaults to `false`.
pub fn op_focus_direction(
    store: &mut ObjectModelStore,
    req: &FocusDirectionRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let active_wid = sess
        .active_window_id
        .clone()
        .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?;
    let widx = sess
        .windows
        .iter()
        .position(|w| w.window_id == active_wid)
        .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?;

    let prev_focus = active_focus_place(sess);
    let w = &mut sess.windows[widx];
    let mut rects = Vec::new();
    for (li, l) in w.layers.iter().enumerate() {
        if l.state == Some(LayerState::Minimized) {
            continue;
        }
        if let Some(ref root) = l.root {
            collect_tree_rects(root, l.bounds, li, &mut rects);
        }
    }
    let Some(ref cur_id) = w.focused_block_id else {
        return Ok(OpOutput::simple(
            RevisionResponse {
                revision: sess.revision,
            },
            Vec::new(),
        ));
    };
    let Some((_, cur_rect, _)) = rects.iter().find(|(id, _, _)| id == cur_id).cloned() else {
        return Ok(OpOutput::simple(
            RevisionResponse {
                revision: sess.revision,
            },
            Vec::new(),
        ));
    };

    let center = |r: Rect| (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    let (cx, cy) = center(cur_rect);
    const EPS: f64 = 1e-6;

    // Score candidate in direction: smaller primary distance, then smaller orthogonal distance,
    // then HIGHER layer_idx (front layer tie-break).
    let pick_best = |wrap_pass: bool| -> Option<BlockId> {
        let mut best: Option<(f64, f64, usize, BlockId)> = None;
        for (bid, r, li) in &rects {
            if bid == cur_id {
                continue;
            }
            let (tx, ty) = center(*r);
            let (primary, ortho) = match req.direction {
                FocusDirection::Left => {
                    if !wrap_pass {
                        if tx >= cx - EPS {
                            continue;
                        }
                        (cx - tx, (ty - cy).abs())
                    } else {
                        // Wrap to rightmost pane
                        (1.0 - tx, (ty - cy).abs())
                    }
                }
                FocusDirection::Right => {
                    if !wrap_pass {
                        if tx <= cx + EPS {
                            continue;
                        }
                        (tx - cx, (ty - cy).abs())
                    } else {
                        // Wrap to leftmost pane
                        (tx, (ty - cy).abs())
                    }
                }
                FocusDirection::Up => {
                    if !wrap_pass {
                        if ty >= cy - EPS {
                            continue;
                        }
                        (cy - ty, (tx - cx).abs())
                    } else {
                        (1.0 - ty, (tx - cx).abs())
                    }
                }
                FocusDirection::Down => {
                    if !wrap_pass {
                        if ty <= cy + EPS {
                            continue;
                        }
                        (ty - cy, (tx - cx).abs())
                    } else {
                        (ty, (tx - cx).abs())
                    }
                }
            };
            let better = match &best {
                None => true,
                Some((bp, bo, bli, _)) => {
                    if (primary - bp).abs() > EPS {
                        primary < *bp
                    } else if (ortho - bo).abs() > EPS {
                        ortho < *bo
                    } else {
                        *li > *bli
                    }
                }
            };
            if better {
                best = Some((primary, ortho, *li, bid.clone()));
            }
        }
        best.map(|(_, _, _, id)| id)
    };

    let chosen = pick_best(false).or_else(|| {
        if req.wrap.unwrap_or(false) {
            pick_best(true)
        } else {
            None
        }
    });

    let mut events = Vec::new();
    if let Some(target) = chosen {
        if w.focused_block_id.as_ref() != Some(&target) {
            set_window_focus(w, &target);
            sess.revision += 1;
            events.push(sess_event(
                &req.session_id,
                SessionEvent::SessionViewChanged(RevisionPayload {
                    revision: sess.revision,
                }),
            ));
        }
    }
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    Ok(OpOutput {
        value: RevisionResponse {
            revision: sess.revision,
        },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// 5. Floating Layers
// ---------------------------------------------------------------------------

/// Pre-validate `session.new_layer` target window, bounds, and limits before spawning PTYs.
pub fn validate_new_layer_target(
    store: &ObjectModelStore,
    limits: &ServerLimits,
    held_blocks: usize,
    req: &NewLayerRequest,
    new_block_count: usize,
) -> Result<(usize, Rect), RpcError> {
    let rect = req
        .bounds
        .validate()
        .map_err(|msg| RpcError::new(ErrorCode::BadRequest, msg))?;
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &store.sessions[sidx];
    let widx = if let Some(ref wid) = req.window_id {
        sess.windows
            .iter()
            .position(|w| &w.window_id == wid)
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no window {wid}")))?
    } else {
        let active = sess
            .active_window_id
            .as_ref()
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?;
        sess.windows
            .iter()
            .position(|w| &w.window_id == active)
            .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "session has no windows"))?
    };
    let w = &sess.windows[widx];
    limits.check_panes(&w.window_id, w.block_ids().len(), new_block_count)?;
    limits.check_blocks(store.blocks.len() + held_blocks, new_block_count)?;
    Ok((widx, rect))
}

/// `session.new_layer`: create a floating layer in front of all other floating layers.
pub fn op_new_layer(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    held_blocks: usize,
    req: &NewLayerRequest,
    prepared_blocks: Vec<PreparedBlock>,
) -> Result<OpOutput<NewLayerResponse>, RpcError> {
    let (widx, rect) =
        validate_new_layer_target(store, limits, held_blocks, req, prepared_blocks.len())?;

    let layout = req.resolved_layout().ok_or_else(|| {
        RpcError::new(ErrorCode::BadRequest, "session.new_layer requires layout")
    })?;
    let block_ids: Vec<BlockId> = prepared_blocks.iter().map(|b| b.block_id.clone()).collect();
    let (root, _) = compile_layout_tree(&layout, &block_ids)?;
    let first_block = block_ids.first().cloned();
    let layer_id = mint_layer_id();

    for pb in prepared_blocks {
        insert_block_sorted(store, pb.into_entity(req.session_id.clone()));
    }

    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let prev_focus = active_focus_place(sess);
    let prev_active = sess.active_window_id.clone();
    let wid = sess.windows[widx].window_id.clone();

    sess.windows[widx].layers.push(LayerEntity {
        layer_id: layer_id.clone(),
        kind: LayerKind::Floating,
        bounds: rect,
        state: None,
        root: Some(root),
        last_focused_block_id: first_block.clone(),
    });
    if req.focus.unwrap_or(true) {
        if let Some(ref fb) = first_block {
            set_window_focus(&mut sess.windows[widx], fb);
        }
        sess.active_window_id = Some(wid);
    }

    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    let mut events = Vec::with_capacity(block_ids.len() + 2);
    for bid in &block_ids {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::BlockCreated(BlockRef {
                block_id: bid.clone(),
            }),
        ));
    }
    if active_changed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: sess.active_window_id.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    Ok(OpOutput {
        value: NewLayerResponse {
            layer_id,
            block_ids,
            revision: rev,
        },
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// `session.float_block`: move a tiled block into a new frontmost floating layer.
pub fn op_float_block(
    store: &mut ObjectModelStore,
    req: &FloatBlockRequest,
) -> Result<OpOutput<LayerResponse>, RpcError> {
    let rect = req
        .bounds
        .validate()
        .map_err(|msg| RpcError::new(ErrorCode::BadRequest, msg))?;
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let widx = sess
        .windows
        .iter()
        .position(|w| w.block_ids().contains(&&req.block_id))
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("block {} is not placed", req.block_id),
            )
        })?;

    let w = &mut sess.windows[widx];
    let li = w
        .layers
        .iter()
        .position(|l| l.root.as_ref().is_some_and(|r| r.contains_block(&req.block_id)))
        .unwrap();
    if w.layers[li].kind == LayerKind::Floating {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            format!("block {} is already in a floating layer", req.block_id),
        ));
    }

    // Remove from tiled layer (tiled layer stays even if root becomes None).
    if let Some(root) = w.layers[0].root.take() {
        let (nr, _) = remove_leaf_tracking_split(root, &req.block_id);
        w.layers[0].root = nr;
    }
    if w.layers[0].last_focused_block_id.as_ref() == Some(&req.block_id) {
        w.layers[0].last_focused_block_id = None;
    }
    if w.tiled_zoomed_block_id.as_ref() == Some(&req.block_id) {
        w.tiled_zoomed_block_id = None;
    }
    if w.zoomed_block_id.as_ref() == Some(&req.block_id) {
        w.zoomed_block_id = None;
    }

    let layer_id = mint_layer_id();
    w.layers.push(LayerEntity {
        layer_id: layer_id.clone(),
        kind: LayerKind::Floating,
        bounds: rect,
        state: None,
        root: Some(TreeNode::Block {
            block_id: req.block_id.clone(),
        }),
        last_focused_block_id: Some(req.block_id.clone()),
    });
    if w.focused_block_id.as_ref() == Some(&req.block_id) {
        set_window_focus(w, &req.block_id);
    } else {
        repair_window_focus(w);
    }

    sess.revision += 1;
    let rev = sess.revision;
    let events = vec![sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    )];
    Ok(OpOutput::simple(
        LayerResponse {
            layer_id,
            revision: rev,
        },
        events,
    ))
}

/// `session.close_layer`: close a floating layer and all of its blocks.
pub fn op_close_layer(
    store: &mut ObjectModelStore,
    req: &LayerRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    let (widx, li) = store.sessions[sidx]
        .windows
        .iter()
        .enumerate()
        .find_map(|(wi, w)| {
            w.layers
                .iter()
                .position(|l| l.layer_id == req.layer_id)
                .map(|li| (wi, li))
        })
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("no layer {} in session {}", req.layer_id, req.session_id),
            )
        })?;

    if store.sessions[sidx].windows[widx].layers[li].kind == LayerKind::Tiled {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot close the tiled layer",
        ));
    }

    let prev_focus = active_focus_place(&store.sessions[sidx]);
    let prev_active = store.sessions[sidx].active_window_id.clone();

    let layer = store.sessions[sidx].windows[widx].layers.remove(li);
    let closed_blocks: Vec<BlockId> = layer.block_ids().into_iter().cloned().collect();
    let closed_set: BTreeSet<BlockId> = closed_blocks.iter().cloned().collect();
    store.blocks.retain(|b| !closed_set.contains(&b.block_id));

    let sess = &mut store.sessions[sidx];
    let wid = sess.windows[widx].window_id.clone();
    let window_closed = sess.windows[widx].block_ids().is_empty();
    if window_closed {
        sess.windows.remove(widx);
        if sess.active_window_id.as_ref() == Some(&wid) {
            sess.active_window_id = sess
                .windows
                .get(widx)
                .or_else(|| sess.windows.last())
                .map(|w| w.window_id.clone());
        }
    } else {
        repair_window_focus(&mut sess.windows[widx]);
    }
    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;
    let new_focus = active_focus_place(sess);
    let focus_push = if new_focus != prev_focus {
        new_focus
    } else {
        None
    };

    let mut events = Vec::new();
    for bid in &closed_blocks {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::BlockClosed(BlockRef {
                block_id: bid.clone(),
            }),
        ));
    }
    if window_closed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::WindowClosed(WindowRef { window_id: wid }),
        ));
    }
    if active_changed {
        events.push(sess_event(
            &req.session_id,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: sess.active_window_id.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    Ok(OpOutput {
        value: RevisionResponse { revision: rev },
        events,
        focus_push,
        kill_blocks: closed_blocks,
    })
}

/// `session.raise_layer` / `session.lower_layer`.
pub fn op_restack_layer(
    store: &mut ObjectModelStore,
    req: &RestackLayerRequest,
    raise: bool,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    if req.relative_layer_id.as_ref() == Some(&req.layer_id) {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot restack a layer relative to itself",
        ));
    }
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let (widx, li) = sess
        .windows
        .iter()
        .enumerate()
        .find_map(|(wi, w)| {
            w.layers
                .iter()
                .position(|l| l.layer_id == req.layer_id)
                .map(|li| (wi, li))
        })
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no layer {}", req.layer_id)))?;

    if sess.windows[widx].layers[li].kind == LayerKind::Tiled {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot restack the tiled layer",
        ));
    }

    if let Some(ref rel_id) = req.relative_layer_id {
        let (rel_wi, rel_li) = sess
            .windows
            .iter()
            .enumerate()
            .find_map(|(wi, w)| {
                w.layers
                    .iter()
                    .position(|l| &l.layer_id == rel_id)
                    .map(|li| (wi, li))
            })
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no layer {rel_id}")))?;
        if rel_wi != widx {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "relative_layer_id is in a different window",
            ));
        }
        if sess.windows[widx].layers[rel_li].kind == LayerKind::Tiled {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "cannot restack a floating layer relative to the tiled layer",
            ));
        }
    }

    let w = &mut sess.windows[widx];
    let orig: Vec<LayerId> = w.layers.iter().map(|l| l.layer_id.clone()).collect();
    let layer = w.layers.remove(li);
    if let Some(ref rel_id) = req.relative_layer_id {
        let rpos = w.layers.iter().position(|l| &l.layer_id == rel_id).unwrap();
        let insert_at = if raise { rpos + 1 } else { rpos.max(1) };
        w.layers.insert(insert_at, layer);
    } else if raise {
        w.layers.push(layer);
    } else {
        w.layers.insert(1, layer);
    }
    let next: Vec<LayerId> = w.layers.iter().map(|l| l.layer_id.clone()).collect();
    let mut events = Vec::new();
    if next != orig {
        sess.revision += 1;
        events.push(sess_event(
            &req.session_id,
            SessionEvent::SessionViewChanged(RevisionPayload {
                revision: sess.revision,
            }),
        ));
    }
    Ok(OpOutput::simple(
        RevisionResponse {
            revision: sess.revision,
        },
        events,
    ))
}

/// `session.resize_layer`: update a floating layer's bounds.
pub fn op_resize_layer(
    store: &mut ObjectModelStore,
    req: &ResizeLayerRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let rect = req
        .bounds
        .validate()
        .map_err(|msg| RpcError::new(ErrorCode::BadRequest, msg))?;
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let (widx, li) = sess
        .windows
        .iter()
        .enumerate()
        .find_map(|(wi, w)| {
            w.layers
                .iter()
                .position(|l| l.layer_id == req.layer_id)
                .map(|li| (wi, li))
        })
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no layer {}", req.layer_id)))?;

    if sess.windows[widx].layers[li].kind == LayerKind::Tiled {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "cannot resize the tiled layer",
        ));
    }

    sess.windows[widx].layers[li].bounds = rect;
    sess.revision += 1;
    let rev = sess.revision;
    let events = vec![sess_event(
        &req.session_id,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    )];
    Ok(OpOutput::simple(RevisionResponse { revision: rev }, events))
}

/// `session.set_layer_state`: minimize or restore a layer; `focus: true` raises, focuses,
/// and activates its window in one revision.
pub fn op_set_layer_state(
    store: &mut ObjectModelStore,
    req: &SetLayerStateRequest,
) -> Result<OpOutput<RevisionResponse>, RpcError> {
    let sidx = session_idx(store, &req.session_id)?;
    let sess = &mut store.sessions[sidx];
    let (widx, li) = sess
        .windows
        .iter()
        .enumerate()
        .find_map(|(wi, w)| {
            w.layers
                .iter()
                .position(|l| l.layer_id == req.layer_id)
                .map(|li| (wi, li))
        })
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no layer {}", req.layer_id)))?;

    let prev_focus = active_focus_place(sess);
    let prev_active = sess.active_window_id.clone();
    let wid = sess.windows[widx].window_id.clone();

    match req.state {
        LayerState::Minimized => {
            if req.focus == Some(true) {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "cannot set focus=true while minimizing a layer",
                ));
            }
            let w = &mut sess.windows[widx];
            if w.layers[li].kind == LayerKind::Tiled {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "cannot minimize the tiled layer",
                ));
            }
            // Check Invariant 4: at least one other layer must remain visible and non-empty.
            let other_visible = w
                .layers
                .iter()
                .enumerate()
                .any(|(i, l)| i != li && l.root.is_some() && l.state != Some(LayerState::Minimized));
            if !other_visible {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "cannot minimize the layer holding the window's last visible blocks",
                ));
            }
            let was_minimized = w.layers[li].state == Some(LayerState::Minimized);
            w.layers[li].state = Some(LayerState::Minimized);
            repair_window_focus(w);
            let mut events = Vec::new();
            if !was_minimized {
                sess.revision += 1;
                events.push(sess_event(
                    &req.session_id,
                    SessionEvent::SessionViewChanged(RevisionPayload {
                        revision: sess.revision,
                    }),
                ));
            }
            let new_focus = active_focus_place(sess);
            let focus_push = if new_focus != prev_focus {
                new_focus
            } else {
                None
            };
            Ok(OpOutput {
                value: RevisionResponse {
                    revision: sess.revision,
                },
                events,
                focus_push,
                kill_blocks: Vec::new(),
            })
        }
        LayerState::Normal => {
            let w = &mut sess.windows[widx];
            let want_focus = req.focus.unwrap_or(false);
            if want_focus && w.layers[li].root.is_none() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "cannot focus an empty layer",
                ));
            }
            let prev_order: Vec<LayerId> = w.layers.iter().map(|l| l.layer_id.clone()).collect();
            let prev_state = w.layers[li].state;
            let prev_win_focus = w.focused_block_id.clone();

            w.layers[li].state = None;
            let target_li = if want_focus && w.layers[li].kind == LayerKind::Floating {
                let layer = w.layers.remove(li);
                w.layers.push(layer);
                w.layers.len() - 1
            } else {
                li
            };

            if want_focus {
                let l = &w.layers[target_li];
                let target_bid = w
                    .tiled_zoomed_block_id
                    .clone()
                    .filter(|_| l.kind == LayerKind::Tiled)
                    .or_else(|| l.last_focused_block_id.clone())
                    .or_else(|| l.block_ids().first().map(|b| (*b).clone()));
                if let Some(bid) = target_bid {
                    set_window_focus(w, &bid);
                }
                sess.active_window_id = Some(wid);
            }

            let next_order: Vec<LayerId> = sess.windows[widx]
                .layers
                .iter()
                .map(|l| l.layer_id.clone())
                .collect();
            let active_changed = sess.active_window_id != prev_active;
            let changed = prev_state != None
                || next_order != prev_order
                || sess.windows[widx].focused_block_id != prev_win_focus
                || active_changed;

            let mut events = Vec::new();
            if changed {
                sess.revision += 1;
                if active_changed {
                    events.push(sess_event(
                        &req.session_id,
                        SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                            window_id: sess.active_window_id.clone(),
                        }),
                    ));
                }
                events.push(sess_event(
                    &req.session_id,
                    SessionEvent::SessionViewChanged(RevisionPayload {
                        revision: sess.revision,
                    }),
                ));
            }
            let new_focus = active_focus_place(sess);
            let focus_push = if new_focus != prev_focus {
                new_focus
            } else {
                None
            };
            Ok(OpOutput {
                value: RevisionResponse {
                    revision: sess.revision,
                },
                events,
                focus_push,
                kill_blocks: Vec::new(),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// 6. Undo Restore Operations (`client.undo_close`)
// ---------------------------------------------------------------------------

/// Restore a `HeldBlock` into `store` per `PROTOCOL_V2.md` §Undo.
pub fn op_undo_restore_block(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    held: HeldBlock,
) -> Result<OpOutput<(SessionId, WindowId, BlockId)>, RpcError> {
    let sid = held.block.session_id.clone();
    let bid = held.block.block_id.clone();
    let sidx = session_idx(store, &sid)?;
    let existing_splits = all_split_ids_in_store(store);
    let existing_layers = all_layer_ids_in_store(store);
    let window_exists_elsewhere = store
        .sessions
        .iter()
        .enumerate()
        .any(|(i, s)| i != sidx && s.windows.iter().any(|w| w.window_id == held.window_id));

    let sess = &mut store.sessions[sidx];
    let prev_active = sess.active_window_id.clone();

    let (widx, created_window_label) = if let Some(wi) =
        sess.windows.iter().position(|w| w.window_id == held.window_id)
    {
        limits.check_panes(&held.window_id, sess.windows[wi].block_ids().len(), 1)?;
        (wi, None)
    } else {
        limits.check_windows(sess.windows.len(), 1)?;
        let (new_wid, new_label, insert_idx) = if window_exists_elsewhere {
            let wid = mint_window_id();
            let lbl = default_label("Window", wid.as_str());
            (wid, lbl, sess.windows.len())
        } else {
            (
                held.window_id.clone(),
                held.window_label.clone(),
                held.window_index.min(sess.windows.len()),
            )
        };
        let tiled_lid = if held.layer_kind == LayerKind::Tiled
            && !existing_layers.contains(&held.layer_id)
        {
            held.layer_id.clone()
        } else {
            mint_layer_id()
        };
        let new_win = WindowEntity {
            window_id: new_wid,
            label: new_label.clone(),
            layers: vec![LayerEntity {
                layer_id: tiled_lid.clone(),
                kind: LayerKind::Tiled,
                bounds: FULL_RECT,
                state: None,
                root: None,
                last_focused_block_id: None,
            }],
            focused_block_id: None,
            tiled_zoomed_block_id: None,
            zoomed_block_id: None,
            layer_focus_order: vec![tiled_lid],
        };
        sess.windows.insert(insert_idx, new_win);
        (insert_idx, Some(new_label))
    };

    let w = &mut sess.windows[widx];
    let actual_wid = w.window_id.clone();

    // Locate or recreate target layer
    let target_li = if held.layer_kind == LayerKind::Tiled {
        0
    } else if let Some(li) = w.layers.iter().position(|l| l.layer_id == held.layer_id) {
        w.layers[li].state = None;
        li
    } else {
        let lid = if existing_layers.contains(&held.layer_id) {
            mint_layer_id()
        } else {
            held.layer_id.clone()
        };
        let insert_idx = held.layer_stack_index.clamp(1, w.layers.len());
        w.layers.insert(
            insert_idx,
            LayerEntity {
                layer_id: lid,
                kind: LayerKind::Floating,
                bounds: held.layer_bounds,
                state: None,
                root: None,
                last_focused_block_id: None,
            },
        );
        insert_idx
    };

    // Place block in target layer per surviving-siblings rule
    let layer = &mut w.layers[target_li];
    if let Some(root) = layer.root.take() {
        let split_info = held.parent_split.unwrap_or(ParentSplitUndo {
            split_id: mint_split_id(),
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            side: Side::After,
            sibling_block_ids: Vec::new(),
        });
        let split_id = if existing_splits.contains(&split_info.split_id) {
            mint_split_id()
        } else {
            split_info.split_id
        };
        let ratio = if ratio_is_valid(split_info.ratio) {
            split_info.ratio
        } else {
            0.5
        };
        let present: BTreeSet<BlockId> = root.block_ids().into_iter().cloned().collect();
        let surviving: BTreeSet<BlockId> = split_info
            .sibling_block_ids
            .into_iter()
            .filter(|id| present.contains(id))
            .collect();
        if surviving.is_empty() {
            let leaf = TreeNode::Block {
                block_id: bid.clone(),
            };
            let (b, a) = match split_info.side {
                Side::Before => (Box::new(leaf), Box::new(root)),
                Side::After => (Box::new(root), Box::new(leaf)),
            };
            layer.root = Some(TreeNode::Split {
                split_id,
                direction: split_info.direction,
                ratio,
                before: b,
                after: a,
            });
        } else {
            layer.root = Some(split_smallest_covering(
                root,
                &surviving,
                &bid,
                split_id,
                split_info.direction,
                ratio,
                split_info.side,
            ));
        }
    } else {
        layer.root = Some(TreeNode::Block {
            block_id: bid.clone(),
        });
    }

    // Reopened block ends any zoom on another block in its window, becomes focused,
    // and its window becomes active.
    w.zoomed_block_id = None;
    w.tiled_zoomed_block_id = None;
    set_window_focus(w, &bid);
    sess.active_window_id = Some(actual_wid.clone());
    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;

    insert_block_sorted(store, held.block);

    let mut events = Vec::new();
    events.push(sess_event(
        &sid,
        SessionEvent::BlockCreated(BlockRef {
            block_id: bid.clone(),
        }),
    ));
    if let Some(wlbl) = created_window_label {
        events.push(sess_event(
            &sid,
            SessionEvent::WindowCreated(WindowLabelPayload {
                window_id: actual_wid.clone(),
                label: wlbl,
            }),
        ));
    }
    if active_changed {
        events.push(sess_event(
            &sid,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: Some(actual_wid.clone()),
            }),
        ));
    }
    events.push(sess_event(
        &sid,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    let focus_push = Some(FocusPlace {
        session_id: sid.clone(),
        window_id: actual_wid.clone(),
        block_id: bid.clone(),
    });
    Ok(OpOutput {
        value: (sid, actual_wid, bid),
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// Restore a `HeldWindow` into `store` with its old IDs, focus, and zoom.
pub fn op_undo_restore_window(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    held: HeldWindow,
) -> Result<OpOutput<(SessionId, WindowId, Vec<BlockId>)>, RpcError> {
    let sid = held.session_id.clone();
    let wid = held.window.window_id.clone();
    let sidx = session_idx(store, &sid)?;
    limits.check_windows(store.sessions[sidx].windows.len(), 1)?;

    let block_ids: Vec<BlockId> = held.window.block_ids().into_iter().cloned().collect();
    let wlabel = held.window.label.clone();
    let focused_bid = held.window.focused_block_id.clone();

    for b in held.blocks {
        insert_block_sorted(store, b);
    }

    let sess = &mut store.sessions[sidx];
    let prev_active = sess.active_window_id.clone();
    let pos = held.window_index.min(sess.windows.len());
    sess.windows.insert(pos, held.window);
    sess.active_window_id = Some(wid.clone());
    sess.revision += 1;
    let rev = sess.revision;
    let active_changed = sess.active_window_id != prev_active;

    let mut events = Vec::new();
    for bid in &block_ids {
        events.push(sess_event(
            &sid,
            SessionEvent::BlockCreated(BlockRef {
                block_id: bid.clone(),
            }),
        ));
    }
    events.push(sess_event(
        &sid,
        SessionEvent::WindowCreated(WindowLabelPayload {
            window_id: wid.clone(),
            label: wlabel,
        }),
    ));
    if active_changed {
        events.push(sess_event(
            &sid,
            SessionEvent::ActiveWindowChanged(ActiveWindowPayload {
                window_id: Some(wid.clone()),
            }),
        ));
    }
    events.push(sess_event(
        &sid,
        SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
    ));

    let focus_push = focused_bid.map(|bid| FocusPlace {
        session_id: sid.clone(),
        window_id: wid.clone(),
        block_id: bid,
    });
    Ok(OpOutput {
        value: (sid, wid, block_ids),
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// Restore a `HeldSession` into `store` at its clamped previous position.
/// Emits `session_created`, then `session_moved` unless restored at the end.
pub fn op_undo_restore_session(
    store: &mut ObjectModelStore,
    limits: &ServerLimits,
    held: HeldSession,
) -> Result<OpOutput<SessionId>, RpcError> {
    limits.check_sessions(store.sessions.len())?;
    let sid = held.session.session_id.clone();
    let summary = SessionSummary {
        session_id: sid.clone(),
        label: held.session.label.clone(),
    };
    let focus_push = active_focus_place(&held.session);

    let pos = held.session_index.min(store.sessions.len());
    let before_session_id = store.sessions.get(pos).map(|s| s.session_id.clone());
    store.sessions.insert(pos, held.session);
    for b in held.blocks {
        insert_block_sorted(store, b);
    }

    let mut events = vec![Event::SessionCreated(SessionCreatedPayload {
        session: summary,
    })];
    if let Some(before_sid) = before_session_id {
        events.push(Event::SessionMoved(SessionMovedPayload {
            session_id: sid.clone(),
            before_session_id: Some(before_sid),
        }));
    }
    Ok(OpOutput {
        value: sid,
        events,
        focus_push,
        kill_blocks: Vec::new(),
    })
}

/// Validate a block creator name for `block_creator.list` / `session.describe_block`.
pub fn is_known_terminal_creator(name: &str) -> bool {
    is_terminal_creator(name)
}
