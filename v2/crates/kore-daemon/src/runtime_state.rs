//! Runtime-only Kore v2.1 daemon state (`PROTOCOL_V2.md` §Ownership, §Focus history,
//! §Undo, §Client perform/reply).
//!
//! Nothing in this module is persisted to `object_model.json`.
//! Lock hierarchy: `ModelStore::store_lock` -> `RuntimeState::inner` -> `EventBus::inner`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kore_proto::object_model::{
    BlockId, BlockOwner, BlockOwnerChangedPayload, BlockRef, ClientId, ConfirmationChallenge,
    DesiredSize, ErrorCode, Event, FocusEntry, FocusHistory, FocusHistoryReverseRequest,
    FocusPlace, NodeId, OwnMode, PrincipalIdentity, RpcError, SessionEvent, SessionId,
    UNDO_HOLD_SECS,
};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::object_ops::{sess_event, HeldBlock, HeldSession, HeldWindow};

/// One held undo entry in a client's LIFO stack.
#[derive(Debug, Clone)]
pub enum UndoItem {
    Block(HeldBlock),
    Window(HeldWindow),
    Session(HeldSession),
}

impl UndoItem {
    pub fn block_count(&self) -> usize {
        match self {
            UndoItem::Block(_) => 1,
            UndoItem::Window(w) => w.blocks.len(),
            UndoItem::Session(s) => s.blocks.len(),
        }
    }

    pub fn session_id(&self) -> &SessionId {
        match self {
            UndoItem::Block(b) => &b.block.session_id,
            UndoItem::Window(w) => &w.session_id,
            UndoItem::Session(s) => &s.session.session_id,
        }
    }

    pub fn held_block_nodes(&self) -> Vec<(BlockId, NodeId)> {
        match self {
            UndoItem::Block(b) => b
                .block
                .node_id
                .clone()
                .map(|n| vec![(b.block.block_id.clone(), n)])
                .unwrap_or_default(),
            UndoItem::Window(w) => w
                .blocks
                .iter()
                .filter_map(|b| b.node_id.clone().map(|n| (b.block_id.clone(), n)))
                .collect(),
            UndoItem::Session(s) => s
                .blocks
                .iter()
                .filter_map(|b| b.node_id.clone().map(|n| (b.block_id.clone(), n)))
                .collect(),
        }
    }

    /// Blocks whose PTYs must be hung up when this hold expires/drops, and whether
    /// `block_closed` events should be emitted (Rex: held sessions NEVER emit `block_closed`).
    pub fn into_release(self) -> (SessionId, Vec<BlockId>, bool) {
        match self {
            UndoItem::Block(b) => (b.block.session_id, vec![b.block.block_id], true),
            UndoItem::Window(w) => (
                w.session_id,
                w.blocks.into_iter().map(|b| b.block_id).collect(),
                true,
            ),
            UndoItem::Session(s) => (
                s.session.session_id,
                s.blocks.into_iter().map(|b| b.block_id).collect(),
                false,
            ),
        }
    }
}

#[derive(Debug, Clone)]
struct UndoStackEntry {
    item: UndoItem,
    expires_at: Instant,
}

/// Ownership state for a single block (`PROTOCOL_V2.md` §Ownership).
#[derive(Debug, Clone, Default)]
struct BlockOwnership {
    owner: Option<ClientId>,
    /// Most recent `take` claimants (most recent last).
    take_claimants: Vec<ClientId>,
    /// Most recent `request` claimants (most recent last).
    request_claimants: Vec<ClientId>,
}

impl BlockOwnership {
    fn claim(&mut self, client_id: &ClientId, mode: OwnMode) -> Option<Option<ClientId>> {
        let prev = self.owner.clone();
        match mode {
            OwnMode::Take => {
                self.take_claimants.retain(|c| c != client_id);
                self.request_claimants.retain(|c| c != client_id);
                self.take_claimants.push(client_id.clone());
                self.owner = Some(client_id.clone());
            }
            OwnMode::Request => {
                self.request_claimants.retain(|c| c != client_id);
                if !self.take_claimants.contains(client_id) {
                    self.request_claimants.push(client_id.clone());
                }
                if self.owner.is_none() {
                    self.owner = Some(client_id.clone());
                }
            }
        }
        if self.owner != prev {
            Some(prev)
        } else {
            None
        }
    }

    fn disown<F>(&mut self, client_id: &ClientId, is_connected: F) -> Option<Option<ClientId>>
    where
        F: Fn(&ClientId) -> bool,
    {
        self.take_claimants.retain(|c| c != client_id);
        self.request_claimants.retain(|c| c != client_id);
        if self.owner.as_ref() != Some(client_id) {
            return None;
        }
        let prev = self.owner.take();
        self.owner = self
            .take_claimants
            .iter()
            .rev()
            .find(|c| is_connected(c))
            .or_else(|| self.request_claimants.iter().rev().find(|c| is_connected(c)))
            .cloned();
        if self.owner != prev {
            Some(prev)
        } else {
            None
        }
    }
}

/// Pending `client.perform` call waiting for `client.reply`.
struct PendingPerform {
    target_client_id: ClientId,
    tx: oneshot::Sender<Result<Option<Value>, RpcError>>,
}

/// Routing entry for a remote federated block hosted on a peer daemon.
#[derive(Debug, Clone)]
pub struct RemoteBlockRoute {
    pub peer_base_url: String,
    pub peer_token: String,
    pub peer_node_ip: String,
    pub peer_session_id: SessionId,
    pub peer_block_id: BlockId,
}

/// Pending single-use 2FA confirmation entry for high-blast-radius destructive ops.
#[derive(Debug, Clone)]
struct PendingConfirmation {
    principal: PrincipalIdentity,
    action: String,
    target_id: String,
    expires_at: Instant,
}

/// Short-lived exit status record so fast-exiting `run --wait` commands never lose
/// their exit code when auto-closed before the CLI polls `block.method("process")`.
#[derive(Debug, Clone)]
struct RecentExitEntry {
    exit_code: i32,
    recorded_at: Instant,
}

const CONFIRMATION_TTL_SECS: u64 = 30;
const RECENT_EXIT_TTL_SECS: u64 = 120;

struct RuntimeStateInner {
    ownership: BTreeMap<BlockId, BlockOwnership>,
    desired_sizes: BTreeMap<BlockId, Vec<DesiredSize>>,
    block_themes: BTreeMap<BlockId, Value>,
    remote_blocks: BTreeMap<BlockId, RemoteBlockRoute>,
    focus_histories: HashMap<PrincipalIdentity, FocusHistory>,
    undo_stacks: BTreeMap<ClientId, Vec<UndoStackEntry>>,
    undo_ttl: Duration,
    pending_performs: HashMap<String, PendingPerform>,
    pending_confirmations: HashMap<String, PendingConfirmation>,
    recent_exits: HashMap<BlockId, RecentExitEntry>,
    config_generation: u64,
}

/// Thread-safe runtime state shared across RPC handlers and background sweepers.
#[derive(Clone)]
pub struct RuntimeState {
    inner: Arc<Mutex<RuntimeStateInner>>,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeState {
    pub fn new() -> Self {
        Self::with_undo_ttl(Duration::from_secs(UNDO_HOLD_SECS))
    }

    pub fn with_undo_ttl(undo_ttl: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RuntimeStateInner {
                ownership: BTreeMap::new(),
                desired_sizes: BTreeMap::new(),
                block_themes: BTreeMap::new(),
                remote_blocks: BTreeMap::new(),
                focus_histories: HashMap::new(),
                undo_stacks: BTreeMap::new(),
                undo_ttl,
                pending_performs: HashMap::new(),
                pending_confirmations: HashMap::new(),
                recent_exits: HashMap::new(),
                config_generation: 1,
            })),
        }
    }

    // -----------------------------------------------------------------------
    // 2FA Blast-Radius Confirmation Challenges & Fast-Exit Status Cache
    // -----------------------------------------------------------------------

    /// Issue a single-use 30-second confirmation token bound to `(principal, action, target_id)`.
    #[allow(clippy::too_many_arguments)]
    pub fn issue_confirmation(
        &self,
        principal: &PrincipalIdentity,
        action: &str,
        target_id: &str,
        target_label: String,
        block_count: usize,
        active_agents: Vec<String>,
        affected_blocks: Vec<String>,
        summary: String,
    ) -> ConfirmationChallenge {
        let now = Instant::now();
        let token = format!("cfm_{}", uuid::Uuid::new_v4().simple());
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pending_confirmations.retain(|_, v| v.expires_at > now);
        if g.pending_confirmations.len() >= 256 {
            if let Some(oldest) = g
                .pending_confirmations
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
            {
                g.pending_confirmations.remove(&oldest);
            }
        }
        g.pending_confirmations.insert(
            token.clone(),
            PendingConfirmation {
                principal: principal.clone(),
                action: action.to_string(),
                target_id: target_id.to_string(),
                expires_at: now + Duration::from_secs(CONFIRMATION_TTL_SECS),
            },
        );
        ConfirmationChallenge {
            token,
            action: action.to_string(),
            target_id: target_id.to_string(),
            target_label,
            block_count,
            active_agents,
            affected_blocks,
            summary,
            expires_in_secs: CONFIRMATION_TTL_SECS,
        }
    }

    /// Consume a confirmation token if it is unexpired and bound to the exact
    /// `(principal, action, target_id)`.
    pub fn consume_confirmation(
        &self,
        token: &str,
        principal: &PrincipalIdentity,
        action: &str,
        target_id: &str,
    ) -> bool {
        let tok = token.trim();
        if tok.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pending_confirmations.retain(|_, v| v.expires_at > now);
        let matches = g.pending_confirmations.get(tok).is_some_and(|e| {
            &e.principal == principal && e.action == action && e.target_id == target_id
        });
        if matches {
            g.pending_confirmations.remove(tok);
        }
        matches
    }

    pub fn record_recent_exit(&self, block_id: BlockId, exit_code: i32) {
        let now = Instant::now();
        let ttl = Duration::from_secs(RECENT_EXIT_TTL_SECS);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.recent_exits
            .retain(|_, v| now.duration_since(v.recorded_at) <= ttl);
        if g.recent_exits.len() >= 512 {
            if let Some(oldest) = g
                .recent_exits
                .iter()
                .min_by_key(|(_, v)| v.recorded_at)
                .map(|(k, _)| k.clone())
            {
                g.recent_exits.remove(&oldest);
            }
        }
        g.recent_exits.insert(
            block_id,
            RecentExitEntry {
                exit_code,
                recorded_at: now,
            },
        );
    }

    pub fn get_recent_exit(&self, block_id: &BlockId) -> Option<i32> {
        let now = Instant::now();
        let ttl = Duration::from_secs(RECENT_EXIT_TTL_SECS);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.recent_exits
            .retain(|_, v| now.duration_since(v.recorded_at) <= ttl);
        g.recent_exits.get(block_id).map(|e| e.exit_code)
    }

    // -----------------------------------------------------------------------
    // Block Ownership
    // -----------------------------------------------------------------------

    pub fn block_owner(&self, block_id: &BlockId) -> Option<ClientId> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ownership
            .get(block_id)
            .and_then(|o| o.owner.clone())
    }

    pub fn own_blocks(
        &self,
        session_id: &SessionId,
        client_id: &ClientId,
        block_ids: &[BlockId],
        mode: OwnMode,
        reason: &str,
    ) -> (Vec<BlockOwner>, Vec<Event>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut result = Vec::with_capacity(block_ids.len());
        let mut events = Vec::new();
        for bid in block_ids {
            let entry = g.ownership.entry(bid.clone()).or_default();
            if let Some(previous) = entry.claim(client_id, mode) {
                events.push(sess_event(
                    session_id,
                    SessionEvent::BlockOwnerChanged(BlockOwnerChangedPayload {
                        block_id: bid.clone(),
                        owner: entry.owner.clone(),
                        previous,
                        reason: reason.to_string(),
                    }),
                ));
            }
            result.push(BlockOwner {
                block_id: bid.clone(),
                owner: entry.owner.clone(),
            });
        }
        (result, events)
    }

    pub fn disown_blocks<F>(
        &self,
        session_id: &SessionId,
        client_id: &ClientId,
        block_ids: &[BlockId],
        reason: &str,
        is_connected: F,
    ) -> (Vec<BlockOwner>, Vec<Event>)
    where
        F: Fn(&ClientId) -> bool,
    {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut result = Vec::with_capacity(block_ids.len());
        let mut events = Vec::new();
        for bid in block_ids {
            let owner = if let Some(entry) = g.ownership.get_mut(bid) {
                if let Some(previous) = entry.disown(client_id, &is_connected) {
                    events.push(sess_event(
                        session_id,
                        SessionEvent::BlockOwnerChanged(BlockOwnerChangedPayload {
                            block_id: bid.clone(),
                            owner: entry.owner.clone(),
                            previous,
                            reason: reason.to_string(),
                        }),
                    ));
                }
                let cur = entry.owner.clone();
                if entry.owner.is_none()
                    && entry.take_claimants.is_empty()
                    && entry.request_claimants.is_empty()
                {
                    g.ownership.remove(bid);
                }
                cur
            } else {
                None
            };
            result.push(BlockOwner {
                block_id: bid.clone(),
                owner,
            });
        }
        (result, events)
    }

    /// Clear ownership, desired sizes, and theme records for blocks.
    /// Remote routing records are owned and removed by `cleanup_killed_ptys` / `grace_reaper`.
    pub fn forget_blocks(&self, block_ids: &[BlockId]) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for bid in block_ids {
            g.ownership.remove(bid);
            g.desired_sizes.remove(bid);
            g.block_themes.remove(bid);
            // Note: do NOT remove `remote_blocks` here; `cleanup_killed_ptys` /
            // `grace_reaper` owns removing `remote_blocks` and closing the remote
            // peer PTY, and `transfer_window` moves blocks without closing them.
        }
    }

    pub fn record_desired_size(
        &self,
        block_id: &BlockId,
        client_id: Option<ClientId>,
        columns: u32,
        rows: u32,
        updated_at: String,
    ) -> Vec<DesiredSize> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let list = g.desired_sizes.entry(block_id.clone()).or_default();
        if let Some(existing) = list.iter_mut().find(|d| d.client_id == client_id) {
            existing.columns = columns;
            existing.rows = rows;
            existing.updated_at = updated_at;
        } else {
            list.push(DesiredSize {
                client_id,
                columns,
                rows,
                updated_at,
            });
        }
        list.clone()
    }

    pub fn desired_sizes(&self, block_id: &BlockId) -> Vec<DesiredSize> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .desired_sizes
            .get(block_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_block_theme(&self, block_id: &BlockId, theme: Value) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .block_themes
            .insert(block_id.clone(), theme);
    }

    pub fn get_block_theme(&self, block_id: &BlockId) -> Option<Value> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .block_themes
            .get(block_id)
            .cloned()
    }

    pub fn register_remote_block(&self, local_block_id: BlockId, route: RemoteBlockRoute) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remote_blocks
            .insert(local_block_id, route);
    }

    pub fn remote_block_route(&self, local_block_id: &BlockId) -> Option<RemoteBlockRoute> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remote_blocks
            .get(local_block_id)
            .cloned()
    }

    pub fn remove_remote_block(&self, local_block_id: &BlockId) -> Option<RemoteBlockRoute> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remote_blocks
            .remove(local_block_id)
    }

    /// Release all blocks owned/claimed by `client_id` across the daemon (e.g. client grace expiry).
    pub fn release_client_ownership<F, G>(
        &self,
        client_id: &ClientId,
        session_of: F,
        is_connected: G,
    ) -> Vec<Event>
    where
        F: Fn(&BlockId) -> Option<SessionId>,
        G: Fn(&ClientId) -> bool,
    {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<BlockId> = g.ownership.keys().cloned().collect();
        let mut events = Vec::new();
        for bid in keys {
            if let Some(entry) = g.ownership.get_mut(&bid) {
                if let Some(previous) = entry.disown(client_id, &is_connected) {
                    if let Some(sid) = session_of(&bid) {
                        events.push(sess_event(
                            &sid,
                            SessionEvent::BlockOwnerChanged(BlockOwnerChangedPayload {
                                block_id: bid.clone(),
                                owner: entry.owner.clone(),
                                previous,
                                reason: "disconnect".to_string(),
                            }),
                        ));
                    }
                }
                if entry.owner.is_none()
                    && entry.take_claimants.is_empty()
                    && entry.request_claimants.is_empty()
                {
                    g.ownership.remove(&bid);
                }
            }
        }
        for list in g.desired_sizes.values_mut() {
            list.retain(|d| d.client_id.as_ref() != Some(client_id));
        }
        events
    }

    // -----------------------------------------------------------------------
    // Focus History (per PrincipalIdentity)
    // -----------------------------------------------------------------------

    pub fn push_focus(&self, principal: &PrincipalIdentity, place: FocusPlace) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.focus_histories
            .entry(principal.clone())
            .or_default()
            .push(place);
    }

    pub fn current_focus_place(&self, principal: &PrincipalIdentity) -> Option<FocusPlace> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .focus_histories
            .get(principal)
            .and_then(|h| h.current_place().cloned())
    }

    pub fn reverse_focus(
        &self,
        principal: &PrincipalIdentity,
        req: &FocusHistoryReverseRequest,
        current: Option<&BlockId>,
        locate: impl Fn(&BlockId) -> Option<FocusPlace>,
    ) -> Option<FocusEntry> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let hist = g.focus_histories.entry(principal.clone()).or_default();
        let entry = hist.reverse(req, current, locate)?;
        hist.reversed_to(entry.place.clone());
        Some(entry)
    }

    // -----------------------------------------------------------------------
    // Undo Holds (per ClientId, 60s TTL)
    // -----------------------------------------------------------------------

    pub fn push_undo(&self, client_id: &ClientId, item: UndoItem) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let exp = Instant::now() + g.undo_ttl;
        g.undo_stacks
            .entry(client_id.clone())
            .or_default()
            .push(UndoStackEntry {
                item,
                expires_at: exp,
            });
    }

    pub fn pop_undo(&self, client_id: &ClientId) -> (Option<UndoItem>, Vec<BlockId>, Vec<Event>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut expired_kills = Vec::new();
        let mut expired_events = Vec::new();
        let Some(stack) = g.undo_stacks.get_mut(client_id) else {
            return (None, expired_kills, expired_events);
        };
        while let Some(top) = stack.pop() {
            if top.expires_at > now {
                return (Some(top.item), expired_kills, expired_events);
            }
            let (sid, bids, emit_closed) = top.item.into_release();
            if emit_closed {
                for bid in &bids {
                    expired_events.push(sess_event(
                        &sid,
                        SessionEvent::BlockClosed(BlockRef {
                            block_id: bid.clone(),
                        }),
                    ));
                }
            }
            expired_kills.extend(bids);
        }
        g.undo_stacks.remove(client_id);
        (None, expired_kills, expired_events)
    }

    /// Total blocks currently held in active undo stacks (counts toward `ServerLimits::max_blocks`).
    pub fn held_block_count(&self) -> usize {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        g.undo_stacks
            .values()
            .flat_map(|s| s.iter())
            .filter(|e| e.expires_at > now)
            .map(|e| e.item.block_count())
            .sum()
    }

    /// All `(block_id, node_id)` pairs currently held for undo (for `ObjectModelStore::home_list_for`).
    pub fn held_block_nodes(&self) -> Vec<(BlockId, NodeId)> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        g.undo_stacks
            .values()
            .flat_map(|s| s.iter())
            .filter(|e| e.expires_at > now)
            .flat_map(|e| e.item.held_block_nodes())
            .collect()
    }

    /// Drop a client's held blocks/windows for `session_id` (on `session.detach`).
    /// Does NOT drop a `HeldSession` on the stack!
    pub fn release_client_session_holds(
        &self,
        client_id: &ClientId,
        session_id: &SessionId,
    ) -> (Vec<BlockId>, Vec<Event>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stack) = g.undo_stacks.get_mut(client_id) else {
            return (Vec::new(), Vec::new());
        };
        let mut kills = Vec::new();
        let mut events = Vec::new();
        let mut kept = Vec::with_capacity(stack.len());
        for entry in stack.drain(..) {
            let drop_it = match &entry.item {
                UndoItem::Block(b) => &b.block.session_id == session_id,
                UndoItem::Window(w) => &w.session_id == session_id,
                UndoItem::Session(_) => false,
            };
            if drop_it {
                let (sid, bids, emit_closed) = entry.item.into_release();
                if emit_closed {
                    for bid in &bids {
                        events.push(sess_event(
                            &sid,
                            SessionEvent::BlockClosed(BlockRef {
                                block_id: bid.clone(),
                            }),
                        ));
                    }
                }
                kills.extend(bids);
            } else {
                kept.push(entry);
            }
        }
        *stack = kept;
        if stack.is_empty() {
            g.undo_stacks.remove(client_id);
        }
        (kills, events)
    }

    /// On `session.destroy` with `undoable: true`, keep the caller's own undoable closes
    /// in that session on its stack, and free every other client's holds in that session.
    /// On permanent destroy (`keep_caller == None`), free ALL clients' holds in that session.
    pub fn release_holds_for_destroyed_session(
        &self,
        session_id: &SessionId,
        keep_caller: Option<&ClientId>,
    ) -> Vec<BlockId> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut kills = Vec::new();
        let mut empty_clients = Vec::new();
        for (cid, stack) in &mut g.undo_stacks {
            if keep_caller == Some(cid) {
                continue;
            }
            let mut kept = Vec::with_capacity(stack.len());
            for entry in stack.drain(..) {
                if entry.item.session_id() == session_id {
                    let (_, bids, _) = entry.item.into_release();
                    kills.extend(bids);
                } else {
                    kept.push(entry);
                }
            }
            *stack = kept;
            if stack.is_empty() {
                empty_clients.push(cid.clone());
            }
        }
        for cid in empty_clients {
            g.undo_stacks.remove(&cid);
        }
        kills
    }

    /// Drop every undo hold for an expired client.
    pub fn release_all_client_holds(&self, client_id: &ClientId) -> (Vec<BlockId>, Vec<Event>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stack) = g.undo_stacks.remove(client_id) else {
            return (Vec::new(), Vec::new());
        };
        let mut kills = Vec::new();
        let mut events = Vec::new();
        for entry in stack {
            let (sid, bids, emit_closed) = entry.item.into_release();
            if emit_closed {
                for bid in &bids {
                    events.push(sess_event(
                        &sid,
                        SessionEvent::BlockClosed(BlockRef {
                            block_id: bid.clone(),
                        }),
                    ));
                }
            }
            kills.extend(bids);
        }
        (kills, events)
    }

    /// Sweep expired undo holds across all clients.
    pub fn sweep_expired_holds(&self) -> (Vec<BlockId>, Vec<Event>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut kills = Vec::new();
        let mut events = Vec::new();
        let mut empty_clients = Vec::new();
        for (cid, stack) in &mut g.undo_stacks {
            let mut kept = Vec::with_capacity(stack.len());
            for entry in stack.drain(..) {
                if entry.expires_at <= now {
                    let (sid, bids, emit_closed) = entry.item.into_release();
                    if emit_closed {
                        for bid in &bids {
                            events.push(sess_event(
                                &sid,
                                SessionEvent::BlockClosed(BlockRef {
                                    block_id: bid.clone(),
                                }),
                            ));
                        }
                    }
                    kills.extend(bids);
                } else {
                    kept.push(entry);
                }
            }
            *stack = kept;
            if stack.is_empty() {
                empty_clients.push(cid.clone());
            }
        }
        for cid in empty_clients {
            g.undo_stacks.remove(&cid);
        }
        (kills, events)
    }

    // -----------------------------------------------------------------------
    // Client Perform / Reply Broker
    // -----------------------------------------------------------------------

    pub fn register_perform(
        &self,
        call_id: String,
        target_client_id: ClientId,
    ) -> oneshot::Receiver<Result<Option<Value>, RpcError>> {
        let (tx, rx) = oneshot::channel();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pending_performs.insert(
            call_id,
            PendingPerform {
                target_client_id,
                tx,
            },
        );
        rx
    }

    pub fn complete_perform(
        &self,
        call_id: &str,
        from_client: &ClientId,
        outcome: Result<Option<Value>, RpcError>,
    ) -> Result<(), RpcError> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let matches = g
            .pending_performs
            .get(call_id)
            .is_some_and(|p| &p.target_client_id == from_client);
        if !matches {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("unknown or expired call_id {call_id:?}"),
            ));
        }
        if let Some(pending) = g.pending_performs.remove(call_id) {
            let _ = pending.tx.send(outcome);
        }
        Ok(())
    }

    pub fn cancel_perform(&self, call_id: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pending_performs.remove(call_id);
    }

    /// Fail all in-flight `client.perform` calls addressed to `client_id` (e.g. disconnect),
    /// returning their `call_id`s so the caller can mark `EventBus::mark_call_ended`.
    pub fn fail_performs_for_client(&self, client_id: &ClientId) -> Vec<String> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<String> = g
            .pending_performs
            .iter()
            .filter_map(|(cid, p)| (&p.target_client_id == client_id).then(|| cid.clone()))
            .collect();
        for call_id in &ids {
            if let Some(pending) = g.pending_performs.remove(call_id) {
                let _ = pending.tx.send(Err(RpcError::new(
                    ErrorCode::ClientUnavailable,
                    format!("client {client_id} disconnected while performing action"),
                )));
            }
        }
        ids
    }

    // -----------------------------------------------------------------------
    // Config Generation
    // -----------------------------------------------------------------------

    pub fn config_generation(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config_generation
    }

    pub fn bump_config_generation(&self) -> u64 {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.config_generation += 1;
        g.config_generation
    }
}
