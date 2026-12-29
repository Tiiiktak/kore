//! Axum HTTP + Unified WS v2 daemon server with dual TCP + `0600` Unix Domain Socket listeners.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_proto::auth::{ct_eq, parse_bearer};
use kore_proto::model::{BlockInfo, BlockStatus, HostInfo};
use kore_proto::object_model::{
    BellPayload, BlockEntity, BlockEventPayload, BlockId, ClipboardWrittenPayload,
    DesktopNotificationPayload, Event, LastExit, ListeningPort, LocalPty, ProcessChangedPayload,
    ProcessInfo, ProgramOwner, ProgramResumeChangedPayload, ProgramStatusChangedPayload,
    ProgramStatusRecord as V2ProgramStatusRecord, ProgramStatusRemovedPayload,
    ProgressReportPayload, PwdChangedPayload, SessionEntity, SessionEvent, SessionEventEnvelope,
    SessionId, StoreChange, TerminalPortsResult, TerminalTitleResult, TERMINAL_CREATOR,
    TERMINAL_SHELL_FLAVOR,
};
use kore_proto::APP_VERSION;
use kore_pty::PtyManager;
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};
use tracing::info;

use crate::api::rpc::RpcIdempotencyCache;
use crate::api::v2_routes;
use crate::auth::{authenticate_request, AuthContext, UdsPeerCred};
use crate::boot;
use crate::cluster::{spawn_hub_join_task, ClusterRegistry};
use crate::data_stream::DataTicketStore;
use crate::event_bus::EventBus;
use crate::hosts_store::HostsStore;
use crate::idempotency::{IdempotencyStore, RecentStartsMap};
use crate::identity::NodeIdentity;
use crate::keymap::KeymapStore;
use crate::layout_tree::LayoutTree;
use crate::model_store::{object_model_path, ModelStore};
use crate::notify::NotifyDispatcher;
use crate::pairing::PairingManager;
use crate::relay_client::RelayController;
use crate::runtime_state::RuntimeState;
use crate::share_store::unix_now;
use crate::state_store::WorkbenchStore;
use crate::sysinfo::detect_self_ip;
use crate::tls::{serve_tls_listener, DaemonTlsIdentity};
use crate::tunnels::TunnelManager;
use crate::ws::dedup::InputDedupCache;
use crate::ws::input_queue::KeyedInputQueues;
use crate::ws::outbox::{PriorityOutbox, WsFrame};
use crate::ws::session::run_ws_session_bounded;
use crate::ws::BroadcastEvent;

pub const EMBEDDED_WORKBENCH_HTML: &str =
    include_str!(concat!(env!("OUT_DIR"), "/embedded_workbench.html"));
const PWA_MANIFEST: &str = include_str!("../../../web/public/manifest.webmanifest");
const PWA_ICON_SVG: &str = include_str!("../../../web/public/icon.svg");
const PWA_ICON_192_PNG: &[u8] = include_bytes!("../../../web/public/icon-192.png");
const PWA_ICON_512_PNG: &[u8] = include_bytes!("../../../web/public/icon-512.png");
const PWA_APPLE_TOUCH_PNG: &[u8] = include_bytes!("../../../web/public/apple-touch-icon.png");
const PWA_SW_JS: &str = include_str!("../../../web/public/sw.js");
const MAX_WS_MSG_BYTES: usize = 4 * 1024 * 1024;

pub use crate::uds::spawn_uds_listener;

/// Request extension injected by middleware indicating whether the connection
/// arrived via the local `0600` Unix Domain Socket (`daemon.sock`).
#[derive(Clone, Copy, Debug)]
pub struct IsLocalUds(pub bool);

fn reconcile_layout_tree_for_blocks(
    blocks: &[kore_proto::model::BlockInfo],
    layout_tree: &Arc<Mutex<LayoutTree>>,
    preserve_unknown_remote: bool,
    healthy_remote_by_peer: Option<&HashMap<String, HashSet<String>>>,
    all_peers_healthy: bool,
    expected_revision: Option<u64>,
) -> Option<LayoutTree> {
    let live_ids: HashSet<String> = blocks
        .iter()
        .filter(|b| !b.ephemeral && b.status != BlockStatus::Exited)
        .map(|b| b.id.clone())
        .collect();
    let local_dead_ids: HashSet<String> = blocks
        .iter()
        .filter(|b| b.ephemeral || b.status == BlockStatus::Exited)
        .map(|b| b.id.clone())
        .collect();
    let mut ordered_ids: Vec<String> = live_ids.iter().cloned().collect();
    ordered_ids.sort_by_key(|id| {
        blocks
            .iter()
            .find(|b| &b.id == id)
            .map(|b| b.created_at)
            .unwrap_or(0)
    });
    let snap = {
        let mut tree = layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(exp_rev) = expected_revision {
            if tree.revision != exp_rev {
                return None;
            }
        }
        // `ensure_leaf` assigns a topology revision of 0 for a tree rebuilt
        // from scratch (for example after a missing or corrupt persisted
        // layout file). Clients only accept authoritative layout updates when
        // the revision advances, so seed the first generated revision.
        let had_root = tree.root.is_some();
        if !had_root && !ordered_ids.is_empty() {
            tree.revision = tree.revision.saturating_add(1);
        }
        let mut changed = false;
        for id in tree.leaf_ids() {
            let should_remove = if local_dead_ids.contains(&id) {
                true
            } else if live_ids.contains(&id) {
                false
            } else if let Some(owner_ip) = tree.remote_owner(&id) {
                // Explicitly owned by a remote peer: only prune if that exact
                // peer responded healthy and no longer reports this block.
                healthy_remote_by_peer
                    .and_then(|m| m.get(owner_ip))
                    .is_some_and(|peer_live| !peer_live.contains(&id))
            } else if let Some(by_peer) = healthy_remote_by_peer {
                all_peers_healthy && !by_peer.values().any(|s| s.contains(&id))
            } else {
                !preserve_unknown_remote
            };
            if should_remove {
                changed |= tree.remove_leaf(&id);
            }
        }
        for id in &ordered_ids {
            changed |= tree.ensure_leaf(id);
        }
        if !had_root && tree.root.is_some() {
            changed = true;
        }
        if let Some(ref root) = tree.root {
            if let Some(focused) = tree.focused_block.as_deref() {
                if !root.contains(focused) {
                    tree.focused_block = Some(root.first_leaf().to_string());
                    changed = true;
                }
            }
        }
        changed.then(|| tree.clone())
    };
    snap
}

fn reconcile_layout_tree(
    pty: &Arc<PtyManager>,
    layout_tree: &Arc<Mutex<LayoutTree>>,
    preserve_unknown_remote: bool,
) -> Option<LayoutTree> {
    let blocks = pty.list_blocks();
    reconcile_layout_tree_for_blocks(&blocks, layout_tree, preserve_unknown_remote, None, false, None)
}

pub(crate) fn sync_layout_from_blocks(st: &DaemonState, blocks: &[kore_proto::model::BlockInfo]) {
    let has_peers = !st.cluster.list_peers().is_empty();
    let Some(tree) = reconcile_layout_tree_for_blocks(blocks, &st.layout_tree, has_peers, None, false, None)
    else {
        return;
    };
    st.persist_layout_tree(&tree);
    let _ = st.broadcast_tx.send(BroadcastEvent::LayoutTree(serde_json::json!({
        "t": "layout_tree",
        "tree": tree,
    })));
}

pub(crate) fn sync_layout_from_cluster(
    st: &DaemonState,
    local_blocks: &[kore_proto::model::BlockInfo],
    healthy_remote_by_peer: &HashMap<String, HashSet<String>>,
    all_peers_healthy: bool,
    expected_revision: u64,
) {
    let Some(tree) = reconcile_layout_tree_for_blocks(
        local_blocks,
        &st.layout_tree,
        false,
        Some(healthy_remote_by_peer),
        all_peers_healthy,
        Some(expected_revision),
    ) else {
        return;
    };
    st.persist_layout_tree(&tree);
    let _ = st.broadcast_tx.send(BroadcastEvent::LayoutTree(serde_json::json!({
        "t": "layout_tree",
        "tree": tree,
    })));
}

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Optional TCP bind address. When `None`, the daemon listens ONLY on the
    /// local `0600` Unix Domain Socket (`<runtime_dir>/daemon.sock`).
    pub bind: Option<SocketAddr>,
    pub host_id: String,
    pub label: String,
    pub token: String,
    pub runtime_dir: PathBuf,
    pub relay_url: Option<String>,
    pub relay_token: Option<String>,
    pub relay_tls_fp: Option<String>,
    pub peers: Vec<String>,
    pub join_url: Option<String>,
    /// Enable HTTPS + WSS on the TCP `--bind` listener (auto-generates self-signed ECDSA P-256 cert if no cert/key provided).
    pub tls_enabled: bool,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub tls_sans: Vec<String>,
}

/// Bounded in-memory cache of paginated `kore.terminal.format` blobs for `blob_read`.
#[derive(Default)]
pub struct FormatBlobCache {
    next_id: u64,
    entries: HashMap<u64, String>,
    order: std::collections::VecDeque<u64>,
}

impl FormatBlobCache {
    const MAX_ENTRIES: usize = 64;

    pub fn insert(&mut self, content: String) -> u64 {
        self.next_id = self.next_id.saturating_add(1).max(1);
        let id = self.next_id;
        while self.order.len() >= Self::MAX_ENTRIES {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
        self.order.push_back(id);
        self.entries.insert(id, content);
        id
    }

    pub fn get(&self, id: u64) -> Option<&str> {
        self.entries.get(&id).map(String::as_str)
    }
}

#[derive(Clone)]
pub struct DaemonState {
    pub host_id: String,
    pub label: String,
    pub hostname: String,
    pub self_ip: String,
    pub bind_port: u16,
    pub runtime_dir: PathBuf,
    pub token: String,
    pub started_at: Instant,
    pub started_epoch: u64,
    /// Unique identifier for this daemon process lifetime (changes on daemon restart).
    pub boot_id: String,
    /// Persistent v2.1 host/node identity (`host_id`, `node_id`, legacy v2.0 alias).
    pub identity: NodeIdentity,
    /// Sealed v2.1 persisted object-model store (`object_model.json`).
    pub model_store: Arc<ModelStore>,
    /// Ordered v2.1 control-plane client registry and event bus.
    pub event_bus: EventBus,
    /// Unified persisted idempotency store (`<runtime_dir>/idempotency.json`)
    /// shared by RPC create methods, `batch.apply`, and `client_request_id`.
    pub idempotency: Arc<IdempotencyStore>,
    /// Persisted idempotency cache for v2.1 create RPCs and `batch.apply`.
    pub rpc_idempotency: RpcIdempotencyCache,
    /// Runtime-only v2.1 state (ownership, focus history, undo holds, perform broker).
    pub runtime: RuntimeState,
    /// Persistent v2.1 host list store (`hosts.json`).
    pub hosts_store: HostsStore,
    /// Single-use `/ws/data` ticket store (`data.connect`, `download_begin`, `upload_begin`).
    pub data_tickets: DataTicketStore,
    /// `kore.toml` keymap, config action registry, and per-client declared actions/scripts.
    pub keymap: KeymapStore,
    /// Configurable server limits (64 sessions / 64 windows / 64 panes / 1024 blocks).
    pub limits: kore_proto::object_model::ServerLimits,
    /// Shutdown signal triggered by `server.stop`.
    pub shutdown_notify: Arc<tokio::sync::Notify>,
    pub pty: Arc<PtyManager>,
    pub store: WorkbenchStore,
    pub pairing: PairingManager,
    pub tls_enabled: bool,
    pub tls_fingerprint: Option<String>,
    pub tls_spki_fingerprint: Option<String>,
    pub cluster: ClusterRegistry,
    pub tunnels: TunnelManager,
    pub notify: NotifyDispatcher,
    pub relay: Arc<Mutex<RelayController>>,
    pub roster_tx: broadcast::Sender<()>,
    pub broadcast_tx: broadcast::Sender<BroadcastEvent>,
    /// Authoritative server-side split layout tree.
    pub layout_tree: Arc<Mutex<LayoutTree>>,
    /// Legacy REST `client_request_id` replay cache (`client_request_id` ->
    /// `(created_at, response_json)`), backed by the unified `idempotency` store.
    pub recent_starts: Arc<Mutex<RecentStartsMap>>,
    /// Bounded `(client_id, block_id)` input sequence deduplication cache for `TERM_INPUT`.
    pub input_dedup: Arc<Mutex<InputDedupCache>>,
    /// Daemon-scoped `(client_id, block_id)` FIFO input queues preserving order across
    /// reconnects and same-connection resubscribes (F1/F2/F3).
    pub input_queues: KeyedInputQueues,
    /// Bounded cache for paginated `kore.terminal.format` / `kore.terminal.blob_read`.
    pub format_blobs: Arc<Mutex<FormatBlobCache>>,
    /// Bounded in-memory store of client-reported panel telemetry (browser/file health).
    pub panel_telemetry: crate::api::panel::PanelTelemetryStore,
    /// HTTP fallback transport sessions (browsers/WebViews without WebSocket).
    pub http_transports: crate::api::transport::HttpTransportRegistry,
}

impl DaemonState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host_id: String,
        label: String,
        hostname: String,
        self_ip: String,
        bind_port: u16,
        token: String,
        relay_url: Option<String>,
        relay_token: Option<String>,
        pty: Arc<PtyManager>,
        runtime_dir: &Path,
    ) -> Self {
        Self::new_with_peers(
            host_id,
            label,
            hostname,
            self_ip,
            bind_port,
            token,
            relay_url,
            relay_token,
            &[],
            pty,
            runtime_dir,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_peers(
        host_id: String,
        label: String,
        hostname: String,
        self_ip: String,
        bind_port: u16,
        token: String,
        relay_url: Option<String>,
        relay_token: Option<String>,
        cli_peers: &[String],
        pty: Arc<PtyManager>,
        runtime_dir: &Path,
    ) -> Self {
        let store = WorkbenchStore::open(runtime_dir);
        let pairing = PairingManager::open(&runtime_dir.join("state"));
        let initial_peers = store.list_peers();
        let cluster = ClusterRegistry::new(initial_peers, &token);
        for raw_peer in cli_peers {
            if let Some(p) = ClusterRegistry::parse_peer_spec(raw_peer, &token) {
                cluster.upsert_peer(crate::cluster::PeerEntry {
                    node_ip: p.node_ip.clone(),
                    hostname: p.label.clone(),
                    label: p.label.clone(),
                    base_url: p.base_url.clone(),
                    token: p.token.clone(),
                    version: String::new(),
                    sessions: 0,
                    last_seen: unix_now(),
                    static_peer: true,
                    host_id: None,
                    node_id: None,
                });
            }
        }
        let notify = NotifyDispatcher::new(store.clone());
        let tunnels = TunnelManager::new();
        let relay = Arc::new(Mutex::new(RelayController::new(relay_url, relay_token)));
        let (roster_tx, _) = broadcast::channel(64);
        let (broadcast_tx, _) = broadcast::channel(128);
        let lt_path = store.layout_tree_path();
        let (initial_tree, seeded_from_backup) =
            if let Some(tree) = crate::share_store::read_json::<LayoutTree>(&lt_path) {
                (tree, false)
            } else if let Some(bak) = crate::migrate::latest_legacy_layout_backup(&lt_path) {
                // First boot after v2.0 -> v2.1 migration: `boot_v2_1` archived
                // `state/layout_tree.json` to `.v2_0`. Seed the in-memory v2.0
                // layout API from the backup so Web / `kore layout` preserve the
                // user's split layout and revisions across the upgrade (N1).
                match crate::share_store::read_json::<LayoutTree>(&bak) {
                    Some(tree) => (tree, true),
                    None => (LayoutTree::default(), false),
                }
            } else {
                (LayoutTree::default(), false)
            };
        if seeded_from_backup && initial_tree.root.is_some() {
            store.save_layout_tree(&initial_tree);
        }
        let layout_tree = Arc::new(Mutex::new(initial_tree));
        let identity = NodeIdentity::ephemeral(host_id.clone());
        let model_store = Arc::new(ModelStore::empty_at(
            object_model_path(runtime_dir),
            identity.host_id.clone(),
            identity.node_id.clone(),
        ));
        let idempotency = Arc::new(IdempotencyStore::new(
            runtime_dir.join(crate::idempotency::IDEMPOTENCY_FILENAME),
        ));
        let state = Self {
            host_id,
            label,
            hostname,
            self_ip,
            bind_port,
            token,
            started_at: Instant::now(),
            started_epoch: unix_now(),
            boot_id: format!("boot_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
            identity,
            model_store,
            event_bus: EventBus::new(),
            idempotency: Arc::clone(&idempotency),
            rpc_idempotency: RpcIdempotencyCache::new(Arc::clone(&idempotency)),
            runtime: RuntimeState::new(),
            runtime_dir: runtime_dir.to_path_buf(),
            hosts_store: HostsStore::open(runtime_dir),
            data_tickets: DataTicketStore::new(),
            keymap: KeymapStore::open(runtime_dir),
            limits: kore_proto::object_model::ServerLimits::default(),
            shutdown_notify: Arc::new(tokio::sync::Notify::new()),
            pty,
            store,
            pairing,
            tls_enabled: false,
            tls_fingerprint: None,
            tls_spki_fingerprint: None,
            cluster,
            tunnels,
            notify,
            relay,
            roster_tx,
            broadcast_tx,
            layout_tree,
            recent_starts: Arc::new(Mutex::new(RecentStartsMap::new(idempotency))),
            input_dedup: Arc::new(Mutex::new(InputDedupCache::new())),
            input_queues: KeyedInputQueues::new(),
            format_blobs: Arc::new(Mutex::new(FormatBlobCache::default())),
            panel_telemetry: crate::api::panel::PanelTelemetryStore::new(),
            http_transports: crate::api::transport::HttpTransportRegistry::new(),
        };
        if !object_model_path(runtime_dir).exists() {
            let has_peers = !state.cluster.list_peers().is_empty();
            if let Some(tree) = reconcile_layout_tree(&state.pty, &state.layout_tree, has_peers) {
                state.persist_layout_tree(&tree);
            }
        }
        state
    }

    pub fn with_v2_1(mut self, identity: NodeIdentity, model_store: Arc<ModelStore>) -> Self {
        self.identity = identity;
        self.model_store = model_store;
        self
    }

    /// Mint a v2.1 `block:<uuidv7>` and look up (or atomically create under the
    /// store lock when zero sessions exist) the real `default` session ID
    /// (`session:<uuidv7>`) from `object_model.json` so concurrent HTTP creates
    /// always agree on the same `KORE_SESSION` (L8).
    pub fn mint_local_block_ids(&self) -> (Option<String>, Option<String>) {
        if !self.model_store.path().exists() {
            return (None, None);
        }
        let block_id = BlockId::from_uuid(crate::identity::mint_uuid_v7()).0;
        let ms = &self.model_store;
        let snap = ms.snapshot();
        if let Some(s) = snap
            .sessions
            .iter()
            .find(|s| s.label == "default")
            .or_else(|| snap.sessions.first())
        {
            return (Some(block_id), Some(s.session_id.0.clone()));
        }
        // Zero sessions in store: create/lookup `"default"` atomically under the
        // store lock so concurrent creates cannot mint disagreeing session IDs.
        let mut chosen: Option<String> = None;
        let _ = ms.mutate_sync(StoreChange::SyncRevision, |s| {
            if let Some(existing) = s
                .sessions
                .iter()
                .find(|sess| sess.label == "default")
                .or_else(|| s.sessions.first())
            {
                chosen = Some(existing.session_id.0.clone());
                return Ok(());
            }
            let sid = SessionId::from_uuid(crate::identity::mint_uuid_v7());
            chosen = Some(sid.0.clone());
            s.sessions.push(SessionEntity {
                session_id: sid,
                label: "default".into(),
                auto_label: "default".into(),
                revision: 1,
                active_window_id: None,
                windows: Vec::new(),
                detached_block_ids: Vec::new(),
            });
            Ok(())
        });
        let session_id = chosen
            .unwrap_or_else(|| SessionId::from_uuid(crate::identity::mint_uuid_v7()).0);
        (Some(block_id), Some(session_id))
    }

    /// Durably record a newly created (or promoted) local PTY block — including
    /// ephemeral `run --wait` / `--ephemeral` blocks (marked via `options`) — in
    /// `object_model.json` BEFORE returning the HTTP response so live blocks
    /// survive daemon restarts (boot step 4) without being reaped as orphans (N2).
    pub fn model_register_local_block(&self, blk: &BlockInfo) -> Result<()> {
        if !self.model_store.path().exists() {
            return Ok(());
        }
        let ms = &self.model_store;
        let bid = BlockId::new(&blk.id);
        let target_sid = SessionId::parse(&blk.session_id)
            .unwrap_or_else(|_| SessionId::from_uuid(crate::identity::mint_uuid_v7()));
        let label = if !blk.custom_title.is_empty() {
            blk.custom_title.clone()
        } else if !blk.name.is_empty() {
            blk.name.clone()
        } else {
            blk.id.clone()
        };
        let host_id = self.identity.host_id.clone();
        let node_id = self.identity.node_id.clone();
        let created_at_ms = blk.created_at.saturating_mul(1000);
        let ephemeral_opts = blk.ephemeral.then(|| serde_json::json!({ "ephemeral": true }));
        let mut created_window_ev: Option<(
            kore_proto::object_model::SessionId,
            kore_proto::object_model::WindowId,
            u64,
        )> = None;
        ms.mutate_sync(StoreChange::SyncRevision, |s| {
            let sess_idx = s
                .sessions
                .iter()
                .position(|sess| sess.session_id == target_sid)
                .or_else(|| s.sessions.iter().position(|sess| sess.label == "default"))
                .or_else(|| (!s.sessions.is_empty()).then_some(0));
            let sid = match sess_idx {
                Some(idx) => s.sessions[idx].session_id.clone(),
                None => {
                    s.sessions.push(SessionEntity {
                        session_id: target_sid.clone(),
                        label: "default".into(),
                        auto_label: "default".into(),
                        revision: 1,
                        active_window_id: None,
                        windows: Vec::new(),
                        detached_block_ids: Vec::new(),
                    });
                    target_sid.clone()
                }
            };
            if let Some(existing) = s.blocks.iter_mut().find(|b| b.block_id == bid) {
                existing.options = ephemeral_opts;
            } else {
                s.blocks.push(BlockEntity {
                    block_id: bid.clone(),
                    session_id: sid.clone(),
                    label,
                    creator_name: TERMINAL_CREATOR.into(),
                    flavor: TERMINAL_SHELL_FLAVOR.into(),
                    host_id,
                    node_id: Some(node_id.clone()),
                    legacy_node_ip: None,
                    options: ephemeral_opts,
                    panel_config: None,
                    created_at_ms,
                    last_exit: None,
                });
                if let Some(sess) = s.sessions.iter_mut().find(|sess| sess.session_id == sid) {
                    if !blk.ephemeral && sess.windows.len() < self.limits.max_windows.max(64) as usize {
                        // Place non-ephemeral REST-created terminals into their own tiled
                        // window in the object model so `kore view`, `kore split`, `kore focus`,
                        // `kore zoom`, and `kore resize` work identically for Web and CLI panes.
                        let wid = kore_proto::object_model::WindowId::from_uuid(
                            crate::identity::mint_uuid_v7(),
                        );
                        let lid = kore_proto::object_model::LayerId::from_uuid(
                            crate::identity::mint_uuid_v7(),
                        );
                        let wlabel = if !blk.custom_title.is_empty() {
                            blk.custom_title.clone()
                        } else if !blk.name.is_empty() {
                            blk.name.clone()
                        } else {
                            "main".into()
                        };
                        sess.windows.push(kore_proto::object_model::WindowEntity {
                            window_id: wid.clone(),
                            label: wlabel,
                            layers: vec![kore_proto::object_model::LayerEntity {
                                layer_id: lid.clone(),
                                kind: kore_proto::object_model::LayerKind::Tiled,
                                state: None,
                                bounds: [0.0, 0.0, 1.0, 1.0],
                                root: Some(kore_proto::object_model::TreeNode::Block {
                                    block_id: bid.clone(),
                                }),
                                last_focused_block_id: Some(bid.clone()),
                            }],
                            focused_block_id: Some(bid.clone()),
                            zoomed_block_id: None,
                            tiled_zoomed_block_id: None,
                            layer_focus_order: vec![lid],
                        });
                        if sess.active_window_id.is_none() {
                            sess.active_window_id = Some(wid.clone());
                        }
                        sess.revision = sess.revision.saturating_add(1);
                        created_window_ev = Some((sid.clone(), wid, sess.revision));
                    } else if !sess.detached_block_ids.contains(&bid) {
                        sess.detached_block_ids.push(bid.clone());
                        sess.detached_block_ids.sort();
                        sess.revision = sess.revision.saturating_add(1);
                    }
                }
            }
            Ok(())
        })?;
        if let Some((sid, wid, rev)) = created_window_ev {
            use kore_proto::object_model::{
                Event, RevisionPayload, SessionEvent, SessionEventEnvelope, WindowLabelPayload,
            };
            self.event_bus.publish(
                Event::SessionEvent(SessionEventEnvelope {
                    session_id: sid.clone(),
                    event: SessionEvent::WindowCreated(WindowLabelPayload {
                        window_id: wid,
                        label: String::new(),
                    }),
                }),
                None,
                None,
            );
            self.event_bus.publish(
                Event::SessionEvent(SessionEventEnvelope {
                    session_id: sid,
                    event: SessionEvent::SessionViewChanged(RevisionPayload { revision: rev }),
                }),
                None,
                None,
            );
        }
        ms.set_local_pty(
            bid,
            Some(LocalPty::Live {
                home: Some(self.identity.node_id.clone()),
            }),
        );
        Ok(())
    }

    /// Async wrapper running `model_register_local_block` on Tokio's blocking
    /// thread pool so JSON serialization + `fsync` never stall async workers (L1).
    pub async fn model_register_local_block_async(&self, blk: BlockInfo) -> Result<()> {
        if !self.model_store.path().exists() {
            return Ok(());
        }
        let st = self.clone();
        tokio::task::spawn_blocking(move || st.model_register_local_block(&blk))
            .await
            .map_err(|e| anyhow::anyhow!("model_register_local_block join error: {e}"))?
    }

    /// Durably remove a killed/closed block from `object_model.json` and local
    /// PTY tracking while maintaining all store invariants.
    pub fn model_remove_block(&self, block_id: &str) {
        if !self.model_store.path().exists() {
            return;
        }
        let ms = &self.model_store;
        let bid = BlockId::new(block_id);
        ms.set_local_pty(bid.clone(), None);
        if let Err(e) = ms.mutate_sync(StoreChange::SyncRevision, |s| {
            let _ = s.remove_block(&bid);
            Ok(())
        }) {
            tracing::warn!(block_id = %block_id, error = %e, "failed to remove block from object_model.json");
        }
    }

    /// Async wrapper running `model_remove_block` on Tokio's blocking pool (L1).
    pub async fn model_remove_block_async(&self, block_id: String) {
        if !self.model_store.path().exists() {
            return;
        }
        let st = self.clone();
        let _ = tokio::task::spawn_blocking(move || st.model_remove_block(&block_id)).await;
    }

    pub fn with_limits(mut self, limits: kore_proto::object_model::ServerLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_runtime(mut self, runtime: RuntimeState) -> Self {
        self.runtime = runtime;
        self
    }

    pub fn notify_roster(&self) {
        let _ = self.roster_tx.send(());
    }

    pub fn broadcast_layout_tree(&self, tree: &LayoutTree) {
        self.persist_layout_tree(tree);
        let _ = self.broadcast_tx.send(BroadcastEvent::LayoutTree(serde_json::json!({
            "t": "layout_tree",
            "tree": tree,
        })));
    }

    pub fn persist_layout_tree(&self, tree: &LayoutTree) {
        // Keep persisting `state/layout_tree.json` while the v2.0 layout API
        // remains the active reader (original `.v2_0` rollback backups are
        // never overwritten, N1).
        self.store.save_layout_tree(tree);
    }

    pub fn layout_ensure_leaf(&self, block_id: &str) {
        let snap = {
            let mut tree = self.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
            tree.ensure_leaf(block_id).then(|| tree.clone())
        };
        if let Some(tree) = snap {
            self.broadcast_layout_tree(&tree);
        }
    }

    pub fn layout_remove_leaf(&self, block_id: &str) {
        self.input_queues.purge_block(block_id);
        self.input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .purge_block(block_id);
        self.model_remove_block(block_id);
        let snap = {
            let mut tree = self.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
            tree.remove_leaf(block_id).then(|| tree.clone())
        };
        if let Some(tree) = snap {
            self.broadcast_layout_tree(&tree);
        }
    }

    /// Ensure every live, non-ephemeral block has a leaf in the authoritative layout.
    ///
    /// This is used after startup recovery and periodic roster refresh so a missed
    /// lifecycle event cannot leave a running terminal invisible to clients.
    pub fn reconcile_layout_blocks(&self) {
        let has_peers = !self.cluster.list_peers().is_empty();
        if let Some(tree) = reconcile_layout_tree(&self.pty, &self.layout_tree, has_peers) {
            self.broadcast_layout_tree(&tree);
        }
    }

    pub fn host_info(&self) -> HostInfo {
        HostInfo {
            host_id: self.host_id.clone(),
            label: self.label.clone(),
            hostname: self.hostname.clone(),
            version: APP_VERSION.to_string(),
            online: true,
            blocks: self.pty.list_blocks().len(),
            uptime_s: self.started_at.elapsed().as_secs(),
        }
    }

    /// Publish a v2.1 `block_event` on the control `EventBus` for `block_id` if
    /// that block belongs to a session in `object_model.json`.
    pub fn publish_terminal_block_event(
        &self,
        block_id: &str,
        name: &str,
        payload: serde_json::Value,
    ) {
        let bid = BlockId::new(block_id);
        let session_id = {
            let snap = self.model_store.snapshot();
            snap.block(&bid).map(|b| b.session_id.clone())
        };
        let Some(session_id) = session_id else {
            return;
        };
        self.event_bus.publish(
            Event::SessionEvent(SessionEventEnvelope {
                session_id,
                event: SessionEvent::BlockEvent(BlockEventPayload {
                    block_id: bid,
                    creator_name: TERMINAL_CREATOR.into(),
                    name: name.into(),
                    payload,
                }),
            }),
            None,
            None,
        );
    }

    /// Bridge daemon-wide `GlobalBlockEvent` emissions from `PtyManager` (OSC 7501
    /// program status, OSC 9/777 notifications, OSC 7577 resume records, title/cwd/bell/
    /// progress/exit) into `WorkbenchStore`, v2.1 `EventBus` (`block_event`), v2.0 WS
    /// broadcasts, and external notification webhooks — even when zero clients are
    /// attached to the emitting pane.
    pub fn spawn_global_event_bridge(&self) -> tokio::task::JoinHandle<()> {
        fn to_v2_owner(
            owner: Option<kore_proto::terminal_event::ProcessOwner>,
        ) -> Option<ProgramOwner> {
            owner.map(|o| ProgramOwner {
                pid: i64::from(o.pid),
                name: o.name,
            })
        }

        fn to_v2_program_status_record(
            r: &kore_proto::terminal_event::RexProgramStatusRecord,
        ) -> V2ProgramStatusRecord {
            V2ProgramStatusRecord {
                id: (!r.id.is_empty()).then(|| r.id.clone()),
                state: r.state.clone(),
                kind: r.kind.clone(),
                progress: r.progress,
                app: (!r.app.is_empty()).then(|| r.app.clone()),
                effective_app: (!r.effective_app.is_empty()).then(|| r.effective_app.clone()),
                title: (!r.title.is_empty()).then(|| r.title.clone()),
                msg: (!r.msg.is_empty()).then(|| r.msg.clone()),
                updated_at: r.updated_at.clone(),
                owner: to_v2_owner(r.owner.clone()),
            }
        }

        #[derive(Default)]
        struct BlockMonitorState {
            proc_generation: u64,
            last_fg: Option<(i64, String)>,
            last_ports: Vec<(u16, String, Option<i64>)>,
            port_first_seen: HashMap<(u16, String), String>,
        }

        let st = self.clone();
        let mut rx = self.pty.subscribe_global_events();
        tokio::spawn(async move {
            let mut monitor_state: HashMap<String, BlockMonitorState> = HashMap::new();
            let mut poll_tick = tokio::time::interval(Duration::from_millis(1500));
            poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip immediate tick at t=0 so startup isn't slowed.
            poll_tick.tick().await;
            loop {
                tokio::select! {
                    _ = poll_tick.tick() => {
                        let running = st.pty.running_block_pids();
                        let active_ids: HashSet<&str> =
                            running.iter().map(|(id, _, _)| id.as_str()).collect();
                        monitor_state.retain(|id, _| active_ids.contains(id.as_str()));
                        if running.is_empty() {
                            continue;
                        }
                        let probed = tokio::task::spawn_blocking(move || {
                            let all_ports = crate::sysinfo::list_listening_ports();
                            let mut per_block = Vec::with_capacity(running.len());
                            for (block_id, child_pid, fg_pgid) in running {
                                let (foreground, _child, ancestors) =
                                    kore_pty::binder::probe_terminal_process(child_pid, fg_pgid);
                                let mut blk_ports = Vec::new();
                                for p in &all_ports {
                                    if let Some(ppid) = p.pid {
                                        if ppid == child_pid
                                            || kore_pty::osc7577::is_pid_in_tree(ppid, child_pid)
                                        {
                                            blk_ports.push((
                                                p.port,
                                                p.bind.clone(),
                                                Some(i64::from(ppid)),
                                                p.process.clone(),
                                            ));
                                        }
                                    }
                                }
                                blk_ports.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                                per_block.push((block_id, foreground, ancestors, blk_ports));
                            }
                            per_block
                        })
                        .await
                        .unwrap_or_default();

                        let now_rfc3339 = kore_proto::terminal_event::format_rfc3339_utc(unix_now());
                        for (block_id, foreground, ancestors, blk_ports) in probed {
                            let entry = monitor_state.entry(block_id.clone()).or_default();
                            let cur_fg = foreground.as_ref().map(|f| (f.pid, f.name.clone()));
                            if cur_fg != entry.last_fg {
                                let had_prev = entry.last_fg.is_some();
                                entry.last_fg = cur_fg;
                                if had_prev || foreground.is_some() {
                                    entry.proc_generation = entry.proc_generation.saturating_add(1);
                                    if let Ok(payload) = serde_json::to_value(ProcessChangedPayload {
                                        generation: entry.proc_generation,
                                        foreground,
                                        ancestors,
                                    }) {
                                        st.publish_terminal_block_event(
                                            &block_id,
                                            "process_changed",
                                            payload,
                                        );
                                    }
                                }
                            }

                            let cur_port_keys: Vec<(u16, String, Option<i64>)> = blk_ports
                                .iter()
                                .map(|(port, addr, pid, _)| (*port, addr.clone(), *pid))
                                .collect();
                            if cur_port_keys != entry.last_ports {
                                entry.last_ports = cur_port_keys;
                                let live_keys: HashSet<(u16, String)> = blk_ports
                                    .iter()
                                    .map(|(port, addr, _, _)| (*port, addr.clone()))
                                    .collect();
                                entry.port_first_seen.retain(|k, _| live_keys.contains(k));
                                let mut ports_out = Vec::with_capacity(blk_ports.len());
                                let mut proc_map: BTreeMap<i64, String> = BTreeMap::new();
                                for (port, addr, pid, proc_name) in blk_ports {
                                    let seen = entry
                                        .port_first_seen
                                        .entry((port, addr.clone()))
                                        .or_insert_with(|| now_rfc3339.clone())
                                        .clone();
                                    if let Some(p) = pid {
                                        proc_map.insert(p, proc_name);
                                    }
                                    ports_out.push(ListeningPort {
                                        port,
                                        address: addr,
                                        protocol: "tcp".into(),
                                        first_seen_at: seen,
                                        pid,
                                    });
                                }
                                let processes: Vec<ProcessInfo> = proc_map
                                    .into_iter()
                                    .map(|(pid, name)| {
                                        u32::try_from(pid)
                                            .ok()
                                            .and_then(kore_pty::binder::read_process_info)
                                            .unwrap_or(ProcessInfo {
                                                pid,
                                                user_id: 0,
                                                name,
                                                user: None,
                                                path: None,
                                                invoked_path: None,
                                                argv0: None,
                                                cwd: None,
                                                script: None,
                                            })
                                    })
                                    .collect();
                                if let Ok(payload) = serde_json::to_value(TerminalPortsResult {
                                    status: "ok".into(),
                                    ports: ports_out,
                                    processes,
                                    truncated: None,
                                    id: None,
                                }) {
                                    st.publish_terminal_block_event(
                                        &block_id,
                                        "ports_changed",
                                        payload,
                                    );
                                }
                            }
                        }
                    }
                    ev = rx.recv() => match ev {
                    Ok(kore_pty::GlobalBlockEvent::ProgramStatusChanged {
                        block_id,
                        block_name,
                        id,
                        record,
                        reason,
                        state,
                    }) => {
                        let sess_name = if block_name.starts_with(crate::api::PREFIX) {
                            block_name.clone()
                        } else {
                            format!("{}{}", crate::api::PREFIX, block_name)
                        };
                        let updated = st
                            .store
                            .upsert_program_activity(&st.self_ip, &sess_name, &state);
                        if let Ok(payload) = serde_json::to_value(ProgramStatusChangedPayload {
                            id: id.clone(),
                            record: to_v2_program_status_record(&record),
                            reason: reason.to_string(),
                        }) {
                            st.publish_terminal_block_event(
                                &block_id,
                                "program_status_changed",
                                payload,
                            );
                        }
                        let _ = st.broadcast_tx.send(BroadcastEvent::Activity(serde_json::json!({
                            "t": "activity",
                            "records": st.store.list_activities(),
                            "block_id": block_id,
                            "activity": state.activity,
                        })));
                        let _ = st.broadcast_tx.send(BroadcastEvent::BlockLifecycle(serde_json::json!({
                            "t": "program_status_changed",
                            "node_ip": st.self_ip,
                            "block_id": block_id,
                            "name": sess_name,
                            "id": id,
                            "record": record,
                            "reason": reason,
                            "activity": state.activity,
                        })));
                        if let Some(rec) = updated {
                            let ev_kind = match rec.state.as_str() {
                                "blocked" => Some("waiting"),
                                "error" => Some("error"),
                                "done" => Some("done"),
                                _ => None,
                            };
                            if let Some(ev) = ev_kind {
                                let notify = st.notify.clone();
                                let sk = rec.session_key.clone();
                                let title = if !rec.title.is_empty() {
                                    rec.title.clone()
                                } else if !rec.app.is_empty() {
                                    rec.app.clone()
                                } else {
                                    sess_name.clone()
                                };
                                let body = if !rec.msg.is_empty() {
                                    rec.msg.clone()
                                } else {
                                    rec.state.clone()
                                };
                                tokio::spawn(async move {
                                    let _ = notify.on_activity_event(ev, &sk, &title, &body).await;
                                });
                            }
                        }
                        st.notify_roster();
                    }
                    Ok(kore_pty::GlobalBlockEvent::ProgramStatusRemoved {
                        block_id,
                        block_name,
                        ids,
                        reason,
                        state,
                    }) => {
                        let sess_name = if block_name.starts_with(crate::api::PREFIX) {
                            block_name.clone()
                        } else {
                            format!("{}{}", crate::api::PREFIX, block_name)
                        };
                        let _ = st
                            .store
                            .upsert_program_activity(&st.self_ip, &sess_name, &state);
                        if !ids.is_empty() {
                            if let Ok(payload) = serde_json::to_value(ProgramStatusRemovedPayload {
                                ids: ids.clone(),
                                reason: reason.to_string(),
                            }) {
                                st.publish_terminal_block_event(
                                    &block_id,
                                    "program_status_removed",
                                    payload,
                                );
                            }
                        }
                        let _ = st.broadcast_tx.send(BroadcastEvent::Activity(serde_json::json!({
                            "t": "activity",
                            "records": st.store.list_activities(),
                            "block_id": block_id,
                            "activity": state.activity,
                        })));
                        let _ = st.broadcast_tx.send(BroadcastEvent::BlockLifecycle(serde_json::json!({
                            "t": "program_status_removed",
                            "node_ip": st.self_ip,
                            "block_id": block_id,
                            "name": sess_name,
                            "ids": ids,
                            "reason": reason,
                            "activity": state.activity,
                        })));
                        st.notify_roster();
                    }
                    Ok(kore_pty::GlobalBlockEvent::Notification {
                        block_id,
                        block_name,
                        source,
                        title,
                        body,
                    }) => {
                        if let Ok(payload) = serde_json::to_value(DesktopNotificationPayload {
                            title: title.clone(),
                            body: body.clone(),
                        }) {
                            st.publish_terminal_block_event(
                                &block_id,
                                "desktop_notification",
                                payload,
                            );
                        }
                        let sess_name = if block_name.starts_with(crate::api::PREFIX) {
                            block_name.clone()
                        } else {
                            format!("{}{}", crate::api::PREFIX, block_name)
                        };
                        let sk = format!("{}/{sess_name}", st.self_ip);
                        let _ = st.broadcast_tx.send(BroadcastEvent::BlockLifecycle(serde_json::json!({
                            "t": "notification",
                            "node_ip": st.self_ip,
                            "block_id": block_id,
                            "name": sess_name,
                            "source": source,
                            "title": title,
                            "body": body,
                        })));
                        let notify = st.notify.clone();
                        let ttl = if title.is_empty() { sess_name } else { title };
                        tokio::spawn(async move {
                            let _ = notify
                                .on_activity_event("notification", &sk, &ttl, &body)
                                .await;
                        });
                    }
                    Ok(kore_pty::GlobalBlockEvent::ProgramResumeChanged {
                        block_id,
                        block_name,
                        records,
                    }) => {
                        let summary_vals: Vec<serde_json::Value> = records
                            .iter()
                            .filter_map(|r| serde_json::to_value(r).ok())
                            .collect();
                        if let Ok(payload) = serde_json::to_value(ProgramResumeChangedPayload {
                            records: summary_vals,
                            reason: "report".into(),
                        }) {
                            st.publish_terminal_block_event(
                                &block_id,
                                "program_resume_changed",
                                payload,
                            );
                        }
                        let _ = st.broadcast_tx.send(BroadcastEvent::BlockLifecycle(serde_json::json!({
                            "t": "program_resume",
                            "node_ip": st.self_ip,
                            "block_id": block_id,
                            "name": block_name,
                            "records": records,
                        })));
                    }
                    Ok(kore_pty::GlobalBlockEvent::TitleChanged {
                        block_id,
                        title,
                        owner,
                    }) => {
                        if let Ok(payload) = serde_json::to_value(TerminalTitleResult {
                            title,
                            owner: to_v2_owner(owner),
                        }) {
                            st.publish_terminal_block_event(&block_id, "title_changed", payload);
                        }
                    }
                    Ok(kore_pty::GlobalBlockEvent::PwdChanged {
                        block_id,
                        pwd,
                        owner,
                    }) => {
                        if let Ok(payload) = serde_json::to_value(PwdChangedPayload {
                            pwd,
                            owner: to_v2_owner(owner),
                        }) {
                            st.publish_terminal_block_event(&block_id, "pwd_changed", payload);
                        }
                    }
                    Ok(kore_pty::GlobalBlockEvent::Bell { block_id }) => {
                        if let Ok(payload) = serde_json::to_value(BellPayload {}) {
                            st.publish_terminal_block_event(&block_id, "bell", payload);
                        }
                    }
                    Ok(kore_pty::GlobalBlockEvent::ProgressReport { block_id, progress }) => {
                        let state_str = serde_json::to_value(progress.state)
                            .ok()
                            .and_then(|v| v.as_str().map(ToString::to_string))
                            .unwrap_or_else(|| "remove".into());
                        let pct = (progress.progress >= 0).then_some(progress.progress as u8);
                        if let Ok(payload) = serde_json::to_value(ProgressReportPayload {
                            state: state_str,
                            progress: pct,
                        }) {
                            st.publish_terminal_block_event(&block_id, "progress_report", payload);
                        }
                    }
                    Ok(kore_pty::GlobalBlockEvent::SemanticPrompt { block_id, event }) => {
                        if let Ok(payload) = serde_json::to_value(&event) {
                            st.publish_terminal_block_event(&block_id, "semantic_prompt", payload);
                        }
                    }
                    Ok(kore_pty::GlobalBlockEvent::ChildExited {
                        block_id,
                        exit_code,
                        error,
                    }) => {
                        let last_exit = LastExit {
                            exit_code,
                            error: error.clone(),
                        };
                        if let Some(mut ms) = monitor_state.remove(&block_id) {
                            if ms.last_fg.is_some() {
                                ms.proc_generation = ms.proc_generation.saturating_add(1);
                                if let Ok(payload) = serde_json::to_value(ProcessChangedPayload {
                                    generation: ms.proc_generation,
                                    foreground: None,
                                    ancestors: Vec::new(),
                                }) {
                                    st.publish_terminal_block_event(
                                        &block_id,
                                        "process_changed",
                                        payload,
                                    );
                                }
                            }
                            if !ms.last_ports.is_empty() {
                                if let Ok(payload) = serde_json::to_value(TerminalPortsResult {
                                    status: "ok".into(),
                                    ports: Vec::new(),
                                    processes: Vec::new(),
                                    truncated: None,
                                    id: None,
                                }) {
                                    st.publish_terminal_block_event(
                                        &block_id,
                                        "ports_changed",
                                        payload,
                                    );
                                }
                            }
                        }
                        let bid = BlockId::new(&block_id);
                        st.runtime.record_recent_exit(bid.clone(), last_exit.exit_code);
                        if let Ok(payload) = serde_json::to_value(&last_exit) {
                            st.publish_terminal_block_event(&block_id, "child_exited", payload);
                        }
                        let blk_info = st.model_store.snapshot().block(&bid).cloned();
                        if let Some(blk_entity) = blk_info {
                            let exit_policy = blk_entity
                                .options
                                .as_ref()
                                .and_then(|o| o.get("exit"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("close");
                            if exit_policy == "keep_open" {
                                if st.model_store.path().exists() {
                                    let ms = Arc::clone(&st.model_store);
                                    let le = last_exit.clone();
                                    let bid_c = bid.clone();
                                    let _ = tokio::task::spawn_blocking(move || {
                                        let _ = ms.mutate_sync(StoreChange::Unrevisioned, |store| {
                                            if let Some(b) =
                                                store.blocks.iter_mut().find(|b| b.block_id == bid_c)
                                            {
                                                b.last_exit = Some(le);
                                            }
                                            Ok(())
                                        });
                                    })
                                    .await;
                                }
                            } else {
                                // Default (`"close"` or omitted): remove exited block from
                                // `object_model.json` and emit layout + `block_closed` events.
                                let req = kore_proto::object_model::BlockCloseRequest {
                                    session_id: blk_entity.session_id.clone(),
                                    block_id: Some(bid.clone()),
                                    window_id: None,
                                    keep_last: None,
                                    undoable: None,
                                };
                                let st_c = st.clone();
                                let bid_c = bid.clone();
                                let _ = tokio::task::spawn_blocking(move || {
                                    let _ = st_c.model_store.mutate_and_commit(
                                        StoreChange::SyncRevision,
                                        |store| crate::object_ops::op_block_close(store, &req, false),
                                        |_store, (op, _, _)| {
                                            st_c.runtime.forget_blocks(&op.kill_blocks);
                                            st_c.event_bus.publish_batch(op.events.clone());
                                        },
                                        |_| {},
                                    );
                                    st_c.model_store.set_local_pty(bid_c.clone(), None);
                                    st_c.input_dedup
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .purge_block(bid_c.as_str());
                                    let snap = {
                                        let mut tree = st_c
                                            .layout_tree
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner());
                                        tree.remove_leaf(bid_c.as_str()).then(|| tree.clone())
                                    };
                                    if let Some(tree) = snap {
                                        st_c.broadcast_layout_tree(&tree);
                                    }
                                })
                                .await;
                                st.notify_roster();
                            }
                        }
                    }
                    Ok(kore_pty::GlobalBlockEvent::ClipboardWritten {
                        block_id,
                        id,
                        selection: _,
                        data,
                        total,
                    }) => {
                        let text = (!data.is_empty() && data.len() <= 64 * 1024).then_some(data);
                        if let Ok(payload) = serde_json::to_value(ClipboardWrittenPayload {
                            text,
                            id: Some(id),
                            bytes: Some(total),
                        }) {
                            st.publish_terminal_block_event(
                                &block_id,
                                "clipboard_written",
                                payload,
                            );
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        })
    }

    pub fn with_tls_identity(mut self, cert_fp: String, spki_fp: Option<String>) -> Self {
        self.tls_enabled = true;
        self.tls_fingerprint = Some(cert_fp);
        self.tls_spki_fingerprint = spki_fp;
        self
    }

    pub fn authorized_master(&self, headers: &HeaderMap, q_token: Option<&str>) -> bool {
        if let Some(v) = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
        {
            if let Some(b) = parse_bearer(v) {
                if ct_eq(b, &self.token) {
                    return true;
                }
            }
        }
        if let Some(qt) = q_token {
            return ct_eq(qt, &self.token);
        }
        false
    }

    pub fn authorized(&self, headers: &HeaderMap, q_token: Option<&str>) -> bool {
        if let Some(v) = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
        {
            if let Some(b) = parse_bearer(v) {
                if ct_eq(b, &self.token) || self.pairing.verify_client_token(b) {
                    return true;
                }
            }
        }
        if let Some(qt) = q_token {
            return ct_eq(qt, &self.token) || self.pairing.verify_client_token(qt);
        }
        false
    }
}

fn build_router_with_uds(state: DaemonState, is_uds: bool) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/manifest.webmanifest", get(pwa_manifest_handler))
        .route("/icon.svg", get(pwa_icon_handler))
        .route("/icon-192.png", get(pwa_icon_192_handler))
        .route("/icon-512.png", get(pwa_icon_512_handler))
        .route("/apple-touch-icon.png", get(pwa_apple_touch_handler))
        .route("/sw.js", get(pwa_sw_handler))
        .route("/health", get(health_handler))
        .route("/healthz", get(health_handler))
        .route("/ws", get(ws_handler))
        .route("/ws/data", get(crate::data_stream::ws_data_handler))
        .merge(v2_routes())
        .layer(Extension(IsLocalUds(is_uds)))
        .with_state(state)
}

/// Build the TCP-facing router (`IsLocalUds(false)` unconditionally — requires Bearer/query token).
pub fn build_router(state: DaemonState) -> Router {
    build_router_with_uds(state, false)
}

/// Build the local UDS-facing router (`IsLocalUds(true)` — only served after `SO_PEERCRED` UID check).
pub fn build_uds_router(state: DaemonState) -> Router {
    build_router_with_uds(state, true)
}

pub async fn serve(cfg: DaemonConfig) -> Result<()> {
    // Acquire the process-lifetime exclusive daemon lock BEFORE PtyManager::boot
    // so a second daemon on the same runtime_dir fails fast without probing or
    // evicting live immortal shims owned by the running daemon.
    kore_proto::fs_sec::ensure_private_dir(&cfg.runtime_dir)
        .map_err(|e| anyhow::anyhow!("verify runtime directory {}: {e}", cfg.runtime_dir.display()))?;
    let lock_path = cfg.runtime_dir.join("daemon.lock");
    let daemon_lock = kore_proto::fs_sec::acquire_exclusive_lock(&lock_path)
        .map_err(|e| anyhow::anyhow!("acquire daemon lock {}: {e}", lock_path.display()))?;
    serve_with_lock(cfg, daemon_lock).await
}

/// Start the daemon using an already-acquired exclusive `daemon.lock` guard.
/// Used by `kore daemon` so the lock is held before reading or creating `token`.
pub async fn serve_with_lock(cfg: DaemonConfig, daemon_lock: std::fs::File) -> Result<()> {
    kore_proto::fs_sec::ensure_private_dir(&cfg.runtime_dir)
        .map_err(|e| anyhow::anyhow!("verify runtime directory {}: {e}", cfg.runtime_dir.display()))?;

    let wb_store = WorkbenchStore::open(&cfg.runtime_dir);
    let peers_pending = !cfg.peers.is_empty() || !wb_store.list_peers().is_empty();
    let boot = boot::boot_v2_1(
        &cfg.runtime_dir,
        None,
        cfg.host_id.clone(),
        &BTreeMap::new(),
        peers_pending,
        &[],
    )
    .await?;
    let pty = Arc::clone(&boot.pty);
    let hostname = std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cfg.label.clone());
    let self_ip = detect_self_ip();

    let tcp_listener = match cfg.bind {
        Some(addr) => Some(TcpListener::bind(addr).await?),
        None => None,
    };
    let bound_port = match &tcp_listener {
        Some(l) => l.local_addr()?.port(),
        None => 0,
    };
    let sock_path = cfg.runtime_dir.join("daemon.sock");
    // In-pane CLI calls prefer the local `0600` UDS socket (`unix://...`) and
    // advertise this node's v2.1 `node_id` in `KORE_HOST`.
    pty.set_server_env(
        format!("unix://{}", sock_path.display()),
        boot.identity.node_id.0.clone(),
    );
    pty.set_server_node_info(cfg.label.clone(), self_ip.clone());

    let mut state = DaemonState::new_with_peers(
        cfg.host_id.clone(),
        cfg.label.clone(),
        hostname.clone(),
        self_ip.clone(),
        bound_port,
        cfg.token.clone(),
        cfg.relay_url.clone(),
        cfg.relay_token.clone(),
        &cfg.peers,
        Arc::clone(&pty),
        &cfg.runtime_dir,
    )
    .with_v2_1(boot.identity.clone(), Arc::clone(&boot.model_store));

    let tls_identity = if cfg.tls_enabled || cfg.tls_cert.is_some() || cfg.tls_key.is_some() {
        let mut sans = cfg.tls_sans.clone();
        sans.push(self_ip.clone());
        sans.push(hostname.clone());
        if let Some(addr) = cfg.bind {
            let ip_s = addr.ip().to_string();
            if ip_s != "0.0.0.0" && ip_s != "::" {
                sans.push(ip_s);
            }
        }
        let id = DaemonTlsIdentity::load_or_create(
            &cfg.runtime_dir,
            cfg.tls_cert.as_deref(),
            cfg.tls_key.as_deref(),
            &hostname,
            &sans,
        )?;
        state = state.with_tls_identity(id.cert_fingerprint.clone(), id.spki_fingerprint.clone());
        Some(id)
    } else {
        None
    };

    if let Some(join_url) = cfg.join_url.filter(|s| !s.trim().is_empty()) {
        if bound_port == 0 {
            anyhow::bail!("--join requires an explicit --bind TCP listener");
        }
        spawn_hub_join_task(
            join_url,
            cfg.token.clone(),
            self_ip,
            hostname,
            cfg.label.clone(),
            bound_port,
            state.tls_enabled,
            boot.identity.host_id.0.clone(),
            boot.identity.node_id.0.clone(),
            Arc::clone(&pty),
        );
    }

    let cp_pty = Arc::clone(&pty);
    let cp_state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        loop {
            tick.tick().await;
            cp_pty.flush_checkpoints();
            let _ = cp_pty.compress_idle_scrollbacks(60);
            let reaped = if cp_state.model_store.path().exists() {
                let snap = cp_state.model_store.snapshot();
                let held_ids: std::collections::HashSet<String> = cp_state
                    .runtime
                    .held_block_nodes()
                    .into_iter()
                    .map(|(bid, _)| bid.0)
                    .collect();
                cp_pty.sweep_exited_matching(15, |b| {
                    !held_ids.contains(&b.id)
                        && (b.ephemeral || snap.block(&BlockId::new(&b.id)).is_none())
                })
            } else {
                cp_pty.sweep_exited_ephemeral(15)
            };
            if !reaped.is_empty() {
                for bid in reaped {
                    cp_state.input_queues.purge_block(&bid);
                    cp_state.input_dedup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .purge_block(&bid);
                    let snap = {
                        let mut tree = cp_state
                            .layout_tree
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        tree.remove_leaf(&bid).then(|| tree.clone())
                    };
                    if let Some(tree) = snap {
                        cp_state.broadcast_layout_tree(&tree);
                    }
                    cp_state.model_remove_block_async(bid).await;
                }
                cp_state.notify_roster();
            }
        }
    });

    if let Some(relay_url) = cfg.relay_url.filter(|s| !s.trim().is_empty()) {
        let rtok = cfg.relay_token.unwrap_or_else(|| cfg.token.clone());
        let mut r = state.relay.lock().unwrap_or_else(|e| e.into_inner());
        r.set_tls_fp(cfg.relay_tls_fp);
        let _ = r.start(state.clone(), Some(relay_url), Some(rtok));
    }

    let global_bridge = state.spawn_global_event_bridge();
    let grace_state = state.clone();
    let grace_reaper = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            grace_state
                .http_transports
                .sweep_idle(Duration::from_secs(90));
            let expired = grace_state.event_bus.sweep_expired_clients();
            let mut kill_ids = Vec::new();
            for (cid, blocks) in expired {
                grace_state.keymap.remove_client(&cid);
                let fail_calls = grace_state.runtime.fail_performs_for_client(&cid);
                for call_id in fail_calls {
                    grace_state.event_bus.mark_call_ended(&cid, &call_id);
                }
                let (hold_kills, hold_events) = grace_state.runtime.release_all_client_holds(&cid);
                kill_ids.extend(hold_kills);
                let owner_events = grace_state.model_store.read_locked(|store| {
                    grace_state.runtime.release_client_ownership(
                        &cid,
                        |bid| store.block(bid).map(|b| b.session_id.clone()),
                        |c| grace_state.event_bus.is_client_connected(c),
                    )
                });
                if !hold_events.is_empty() {
                    grace_state.event_bus.publish_batch(hold_events);
                }
                if !owner_events.is_empty() {
                    grace_state.event_bus.publish_batch(owner_events);
                }
                for bid in blocks {
                    let _ = grace_state.pty.own_block(
                        bid.as_str(),
                        cid.as_str(),
                        kore_proto::wire::ResizeLeaseAction::Disown,
                        None,
                    );
                }
            }
            let (exp_kills, exp_events) = grace_state.runtime.sweep_expired_holds();
            if !exp_events.is_empty() {
                grace_state.event_bus.publish_batch(exp_events);
            }
            kill_ids.extend(exp_kills);
            for bid in kill_ids {
                if let Some(route) = grace_state.runtime.remove_remote_block(&bid) {
                    let st_c = grace_state.clone();
                    tokio::spawn(async move {
                        let url = format!("{}/api/v2/call/block.close", route.peer_base_url.trim_end_matches('/'));
                        let mut rb = st_c.cluster.http().post(&url).json(&serde_json::json!({
                            "session_id": route.peer_session_id,
                            "block_id": route.peer_block_id,
                        }));
                        if !route.peer_token.is_empty() {
                            rb = rb.bearer_auth(&route.peer_token);
                        }
                        let _ = rb.send().await;
                    });
                }
                let _ = grace_state.pty.kill_block(bid.as_str());
                grace_state.data_tickets.close_tunnel_listener(bid.as_str());
                grace_state.input_queues.purge_block(bid.as_str());
                grace_state.model_store.set_local_pty(bid.clone(), None);
                grace_state
                    .input_dedup
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .purge_block(bid.as_str());
            }
        }
    });
    let uds_handle =
        crate::uds::spawn_uds_listener_with_lock(state.clone(), sock_path.clone(), Some(daemon_lock))
            .await?;
    let shutdown_pty = Arc::clone(&pty);
    let shutdown_model = Arc::clone(&boot.model_store);
    let shutdown_sock = sock_path.clone();
    let shutdown_sig = Arc::clone(&state.shutdown_notify);

    if let Some(listener) = tcp_listener {
        let bound_addr = listener.local_addr()?;
        let app = build_router(state);
        if let Some(tls_id) = tls_identity {
            info!(
                bind = %bound_addr,
                uds = %sock_path.display(),
                host_id = %cfg.host_id,
                node_id = %boot.identity.node_id.0,
                tls_fingerprint = %tls_id.cert_fingerprint,
                "kore-daemon v2 listening (HTTPS + WSS)"
            );
            serve_tls_listener(listener, tls_id.acceptor, app, async move {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = shutdown_sig.notified() => {}
                }
                info!("kore-daemon shutting down; flushing object_model.json & VtStore checkpoints (live shims remain running)");
                let _ = shutdown_model.flush_sync();
                shutdown_pty.flush_checkpoints();
                let _ = std::fs::remove_file(&shutdown_sock);
            })
            .await?;
        } else {
            info!(bind = %bound_addr, uds = %sock_path.display(), host_id = %cfg.host_id, node_id = %boot.identity.node_id.0, "kore-daemon v2 listening");
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
                .with_graceful_shutdown(async move {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = shutdown_sig.notified() => {}
                    }
                    info!("kore-daemon shutting down; flushing object_model.json & VtStore checkpoints (live shims remain running)");
                    let _ = shutdown_model.flush_sync();
                    shutdown_pty.flush_checkpoints();
                    let _ = std::fs::remove_file(&shutdown_sock);
                })
                .await?;
        }
    } else {
        info!(uds = %sock_path.display(), host_id = %cfg.host_id, node_id = %boot.identity.node_id.0, "kore-daemon v2 listening (local UDS only)");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = shutdown_sig.notified() => {}
        }
        info!("kore-daemon shutting down; flushing object_model.json & VtStore checkpoints (live shims remain running)");
        let _ = shutdown_model.flush_sync();
        shutdown_pty.flush_checkpoints();
        let _ = std::fs::remove_file(&shutdown_sock);
    }
    uds_handle.abort();
    global_bridge.abort();
    grace_reaper.abort();
    Ok(())
}

#[derive(Deserialize)]
struct WsQuery {
    #[serde(default)]
    token: Option<String>,
}

struct CachedWorkbenchHtml {
    etag: String,
    gzip: axum::body::Bytes,
}

static WORKBENCH_HTML_CACHE: std::sync::OnceLock<CachedWorkbenchHtml> = std::sync::OnceLock::new();

fn workbench_html_cache() -> &'static CachedWorkbenchHtml {
    WORKBENCH_HTML_CACHE.get_or_init(|| {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;
        let raw = EMBEDDED_WORKBENCH_HTML.as_bytes();
        let crc = crc32fast::hash(raw);
        let etag = format!("\"{:08x}-{:x}\"", crc, raw.len());
        let mut enc = GzEncoder::new(Vec::with_capacity(raw.len() / 3), Compression::default());
        let _ = enc.write_all(raw);
        let gzip = axum::body::Bytes::from(enc.finish().unwrap_or_default());
        CachedWorkbenchHtml { etag, gzip }
    })
}

async fn index_handler(headers: HeaderMap) -> Response {
    let cache = workbench_html_cache();
    if let Some(inm) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if inm.split(',').any(|tag| {
            let t = tag.trim();
            let stripped = t.strip_prefix("W/").unwrap_or(t);
            stripped == cache.etag || t == "*"
        }) {
            return (
                StatusCode::NOT_MODIFIED,
                [
                    (axum::http::header::ETAG, cache.etag.as_str()),
                    (axum::http::header::CACHE_CONTROL, "no-cache"),
                    (axum::http::header::VARY, "Accept-Encoding"),
                ],
            )
                .into_response();
        }
    }
    let wants_gzip = headers
        .get(axum::http::header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|enc| {
            enc.split(',').any(|p| {
                let p = p.trim();
                p.starts_with("gzip") && !p.contains("q=0")
            })
        });
    if wants_gzip && !cache.gzip.is_empty() {
        return (
            StatusCode::OK,
            [
                (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (axum::http::header::CONTENT_ENCODING, "gzip"),
                (axum::http::header::ETAG, cache.etag.as_str()),
                (axum::http::header::CACHE_CONTROL, "no-cache"),
                (axum::http::header::VARY, "Accept-Encoding"),
            ],
            cache.gzip.clone(),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::ETAG, cache.etag.as_str()),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
            (axum::http::header::VARY, "Accept-Encoding"),
        ],
        EMBEDDED_WORKBENCH_HTML,
    )
        .into_response()
}

async fn pwa_manifest_handler() -> impl IntoResponse {
    ([(axum::http::header::CONTENT_TYPE, "application/manifest+json; charset=utf-8")], PWA_MANIFEST)
}

async fn pwa_icon_handler() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/svg+xml"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_SVG,
    )
}

async fn pwa_icon_192_handler() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/png"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_192_PNG,
    )
}

async fn pwa_icon_512_handler() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/png"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_512_PNG,
    )
}

async fn pwa_apple_touch_handler() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/png"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_APPLE_TOUCH_PNG,
    )
}

async fn pwa_sw_handler() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        PWA_SW_JS,
    )
}

async fn health_handler(State(st): State<DaemonState>) -> impl IntoResponse {
    Json(serde_json::json!({
        "ok": true,
        "version": APP_VERSION,
        "vt_engine": format!("libghostty-vt {}", kore_pty::vt_engine_version()),
        "tls": st.tls_enabled,
        "tls_fingerprint": st.tls_fingerprint,
        "host": st.host_info(),
    }))
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    headers: HeaderMap,
    Query(q): Query<WsQuery>,
) -> impl IntoResponse {
    let cred = peer_cred.and_then(|e| e.0);
    let auth = match authenticate_request(&st, &headers, is_uds, cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    ws.max_message_size(MAX_WS_MSG_BYTES)
        .on_upgrade(move |socket| handle_unified_ws(st, auth, socket))
}

async fn handle_unified_ws(st: DaemonState, auth: AuthContext, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (in_tx, in_rx) = mpsc::channel::<WsFrame>(512);
    let (outbox, mut out_rx) = PriorityOutbox::new();

    let mut writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            match frame {
                WsFrame::Text(s) => {
                    if sink.send(Message::Text(s)).await.is_err() {
                        break;
                    }
                }
                WsFrame::Binary(b) => {
                    if sink.send(Message::Binary(b.to_vec())).await.is_err() {
                        break;
                    }
                }
                WsFrame::Close { code, reason } => {
                    let _ = sink
                        .send(Message::Close(Some(CloseFrame {
                            code,
                            reason: Cow::Owned(reason),
                        })))
                        .await;
                    let _ = sink.flush().await;
                    break;
                }
            }
        }
    });

    let mut session_task = tokio::spawn(async move {
        run_ws_session_bounded(st, auth, in_rx, outbox).await;
    });

    loop {
        tokio::select! {
            _ = &mut writer => break,
            next = stream.next() => {
                let frame = match next {
                    Some(Ok(Message::Text(txt))) => WsFrame::Text(txt),
                    Some(Ok(Message::Binary(bin))) => WsFrame::Binary(Bytes::from(bin)),
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => continue,
                };
                // Race bounded inbound enqueue against writer shutdown so a saturated
                // `in_tx` can never deadlock teardown when the connection is closed or taken over.
                tokio::select! {
                    _ = &mut writer => break,
                    res = in_tx.send(frame) => {
                        if res.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }

    drop(in_tx);
    if tokio::time::timeout(Duration::from_secs(5), &mut session_task)
        .await
        .is_err()
    {
        session_task.abort();
    }
    writer.abort();
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::model::{BlockInfo, BlockStatus, PaneSize};

    fn block(id: &str, created_at: u64, ephemeral: bool, status: BlockStatus) -> BlockInfo {
        BlockInfo {
            id: id.into(),
            name: format!("kore-{id}"),
            session_id: format!("session-{id}"),
            host_id: "host".into(),
            cwd: "/tmp".into(),
            title: String::new(),
            custom_title: String::new(),
            title_source: String::new(),
            status,
            size: PaneSize::default(),
            seq: 0,
            pid: None,
            fg_process: String::new(),
            fg_pid: None,
            exit_code: None,
            ephemeral,
            agent: None,
            created_at,
            updated_at: created_at,
        }
    }

    #[test]
    fn reconcile_rebuilds_missing_tree_with_positive_revision_and_creation_order() {
        let tree = Arc::new(Mutex::new(LayoutTree::new()));
        let blocks = vec![
            block("b-late", 20, false, BlockStatus::Running),
            block("b-early", 10, false, BlockStatus::Running),
        ];
        let reconciled =
            reconcile_layout_tree_for_blocks(&blocks, &tree, false, None, false, None).unwrap();
        assert_eq!(reconciled.leaf_ids(), vec!["b-early".to_string(), "b-late".to_string()]);
        assert!(reconciled.revision > 0);
        assert_eq!(reconciled.focused_block.as_deref(), Some("b-early"));
    }

    #[test]
    fn reconcile_preserves_split_topology_and_replaces_only_stale_leaves() {
        let tree = Arc::new(Mutex::new(LayoutTree::new()));
        {
            let mut t = tree.lock().unwrap();
            t.split(None, "right", 0.4, "a").unwrap();
            t.split(Some("a"), "down", 0.5, "stale").unwrap();
        }
        let blocks = vec![
            block("a", 1, false, BlockStatus::Running),
            block("b", 2, false, BlockStatus::Running),
        ];
        let reconciled =
            reconcile_layout_tree_for_blocks(&blocks, &tree, false, None, false, None).unwrap();
        assert_eq!(reconciled.leaf_ids(), vec!["a".to_string(), "b".to_string()]);
        match reconciled.root.as_ref().unwrap() {
            crate::layout_tree::SplitNode::Split { .. } => {}
            crate::layout_tree::SplitNode::Leaf { .. } => {
                panic!("expected the original split topology to be preserved")
            }
        }
    }

    #[test]
    fn reconcile_ignores_ephemeral_and_exited_blocks() {
        let tree = Arc::new(Mutex::new(LayoutTree::new()));
        let blocks = vec![
            block("live", 1, false, BlockStatus::Running),
            block("temp", 2, true, BlockStatus::Running),
            block("done", 3, false, BlockStatus::Exited),
        ];
        let reconciled =
            reconcile_layout_tree_for_blocks(&blocks, &tree, false, None, false, None).unwrap();
        assert_eq!(reconciled.leaf_ids(), vec!["live".to_string()]);
    }

    #[test]
    fn reconcile_preserves_remote_panes_per_peer_and_skips_stale_revision() {
        let tree = Arc::new(Mutex::new(LayoutTree::new()));
        let rev_before = {
            let mut t = tree.lock().unwrap();
            t.split(None, "right", 0.5, "local-1").unwrap();
            t.split(Some("local-1"), "right", 0.5, "remote-a").unwrap();
            t.mark_remote("remote-a", "198.51.100.10");
            t.split(Some("remote-a"), "down", 0.5, "remote-b").unwrap();
            t.mark_remote("remote-b", "198.51.100.11");
            t.split(Some("remote-b"), "down", 0.5, "local-dead").unwrap();
            t.revision
        };
        let local_blocks = vec![
            block("local-1", 1, false, BlockStatus::Running),
            block("local-dead", 2, false, BlockStatus::Exited),
        ];
        // Even with preserve_unknown_remote=false (e.g. hub reboot before --join peers
        // heartbeat), explicitly marked remote leaves survive local reconciliation!
        let after_local =
            reconcile_layout_tree_for_blocks(&local_blocks, &tree, false, None, false, None)
                .unwrap();
        assert_eq!(
            after_local.leaf_ids(),
            vec!["local-1".to_string(), "remote-a".to_string(), "remote-b".to_string()]
        );

        // Stale revision from an in-flight fan-out must be skipped completely.
        let mut only_peer_a: HashMap<String, HashSet<String>> = HashMap::new();
        only_peer_a.insert("198.51.100.10".into(), HashSet::new());
        assert!(reconcile_layout_tree_for_blocks(
            &local_blocks,
            &tree,
            false,
            Some(&only_peer_a),
            false,
            Some(rev_before),
        )
        .is_none());

        // Matching revision: Peer A responded healthy with empty live set -> prunes
        // remote-a, while unreachable Peer B's remote-b stays untouched!
        let cur_rev = tree.lock().unwrap().revision;
        let after_partial_cluster = reconcile_layout_tree_for_blocks(
            &local_blocks,
            &tree,
            false,
            Some(&only_peer_a),
            false,
            Some(cur_rev),
        )
        .unwrap();
        assert_eq!(
            after_partial_cluster.leaf_ids(),
            vec!["local-1".to_string(), "remote-b".to_string()]
        );
    }

    #[tokio::test]
    async fn index_handler_supports_gzip_and_etag_304() {
        use axum::http::HeaderValue;
        use flate2::read::GzDecoder;
        use std::io::Read;

        // 1. Request with Accept-Encoding: gzip returns compressed HTML + ETag
        let mut h = HeaderMap::new();
        h.insert(axum::http::header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, deflate"));
        let resp = index_handler(h).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(axum::http::header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()),
            Some("gzip")
        );
        let etag = resp
            .headers()
            .get(axum::http::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("etag header present")
            .to_string();
        let gz_bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
        let mut decoded = String::new();
        GzDecoder::new(&gz_bytes[..]).read_to_string(&mut decoded).unwrap();
        assert_eq!(decoded, EMBEDDED_WORKBENCH_HTML);

        // 2. Conditional request with matching If-None-Match returns 304 Not Modified
        let mut h2 = HeaderMap::new();
        h2.insert(axum::http::header::IF_NONE_MATCH, HeaderValue::from_str(&etag).unwrap());
        let resp2 = index_handler(h2).await;
        assert_eq!(resp2.status(), StatusCode::NOT_MODIFIED);

        // 3. Request without Accept-Encoding returns raw uncompressed HTML
        let resp3 = index_handler(HeaderMap::new()).await;
        assert_eq!(resp3.status(), StatusCode::OK);
        assert!(resp3.headers().get(axum::http::header::CONTENT_ENCODING).is_none());
    }
}
