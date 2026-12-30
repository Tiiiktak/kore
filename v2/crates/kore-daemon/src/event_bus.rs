//! Ordered v2.1 control-plane client registry and event bus
//! (`PROTOCOL_V2.md` §Control protocol and event stream, §Resume, §Event scope).
//!
//! Guarantees:
//! - Per-client gapless monotonic `seq` starting at 1.
//! - Single FIFO Control Lane per connection carrying `welcome`, `response`, and `event`.
//! - Lock hierarchy: `ModelStore::store_lock` -> `EventBus::inner` -> `PriorityOutbox::inner`
//!   (`EventBus` NEVER acquires `ModelStore::store_lock`).
//! - `ReconnectTokens` 60s grace period, lost-welcome predecessor tolerance, and
//!   strict single-connection `Takeover` closing replaced sockets with `1008`.
//! - Byte-bounded per-client `EventRing` (`event_backlog_bytes`, 8 MiB default)
//!   with Kore replay (`replayed: true, next_seq`) and `call_ended` tombstones.
//! - `MAX_MESSAGE_BYTES` (1 MiB) `event_dropped` replacement at the exact same `seq`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kore_proto::auth::generate_token;
use kore_proto::object_model::{
    close_code, decide_resume, input_dedup_key, negotiate_api_revision, validate_instance_id,
    BlockId, CallerKind, ClientConnectionPayload, ClientDisconnectedPayload, ClientInfo,
    ClientKind, ClientPayload, ClientRef, ClientSelfInfo, ConnectionState, ControlHello,
    ControlWelcome, Event, EventFrame, EventRing, EventScope, HostId, InputDedupKey, Limits,
    NodeId, Principal, PrincipalIdentity, Receiver, ReconnectTokens, ResponseFrame, ResumeDecision,
    RpcError, ServerFrame, SessionEvent, SessionEventEnvelope, SessionId, WelcomeClient,
    CLIENT_GRACE_SECS, CONTROL_PROTOCOL, FEATURE_FEDERATION, FEATURE_SNAPSHOT_GHOSTTY_V1,
    KORE_API_MIN_REVISION, KORE_API_REVISION, MAX_MESSAGE_BYTES,
};
use serde_json::Value;

use crate::auth::{AuthContext, OwnedShareScope};
use crate::identity::mint_uuid_v7;
use crate::ws::outbox::{
    ControlSendError, PriorityOutbox, WsFrame, BACKLOG_EXCEEDED_REASON,
};

/// Format current UTC wall-clock time as RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn rfc3339_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    unix_secs_to_rfc3339(secs)
}

/// Convert Unix epoch seconds to an RFC 3339 UTC string (Howard Hinnant's algorithm).
pub fn unix_secs_to_rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Result returned to a WebSocket session after a successful `ControlHello` handshake.
#[derive(Debug, Clone)]
pub struct HandshakeSession {
    pub client_id: kore_proto::object_model::ClientId,
    pub conn_id: u64,
    pub dedup_key: InputDedupKey,
    pub api_revision: u32,
    pub resumed: bool,
    pub replayed: Option<bool>,
    pub client_supports_ghostsnp: bool,
}

/// Handshake rejection reason; the outbox has already been closed with `1008`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeRejected {
    pub code: u16,
    pub reason: String,
}

struct RingEntry {
    seq: u64,
    wire: String,
    event: Event,
    call_id: Option<String>,
}

struct ClientRecord {
    client_id: kore_proto::object_model::ClientId,
    /// Stable monotonic attach/connect order for `session.list_clients` & `client.list`.
    order: u64,
    principal: Principal,
    principal_identity: PrincipalIdentity,
    caller: CallerKind,
    share_scope: Option<OwnedShareScope>,
    self_info: ClientSelfInfo,
    connected_at: String,
    connection_state: ConnectionState,
    connection_lost_at: Option<String>,
    lost_instant: Option<Instant>,
    tokens: ReconnectTokens,
    active_conn_id: u64,
    active_outbox: Option<PriorityOutbox>,
    scope: Option<EventScope>,
    joined: BTreeSet<SessionId>,
    owned_blocks: BTreeSet<BlockId>,
    next_seq: u64,
    ring: VecDeque<RingEntry>,
    ring_bytes: usize,
    ring_discarded: bool,
    event_backlog_max_bytes: usize,
}

impl ClientRecord {
    fn receiver(&self) -> Receiver<'_> {
        Receiver {
            client_id: &self.client_id,
            kind: self.self_info.kind,
            scope: self.scope,
            joined: &self.joined,
            share: self.share_scope.as_ref().map(OwnedShareScope::as_ref),
        }
    }

    fn to_client_info(&self, include_sessions: bool) -> ClientInfo {
        let info = {
            let pub_info = self.self_info.public();
            if pub_info == ClientSelfInfo::default() {
                None
            } else {
                Some(pub_info)
            }
        };
        ClientInfo {
            client_id: self.client_id.clone(),
            principal: self.principal.clone(),
            info,
            connected_at: self.connected_at.clone(),
            connection_state: Some(self.connection_state),
            connection_lost_at: self.connection_lost_at.clone(),
            session_ids: if include_sessions {
                self.joined.iter().cloned().collect()
            } else {
                Vec::new()
            },
        }
    }

    fn last_seq(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    fn ring_summary(&self) -> EventRing {
        EventRing {
            first_seq: if self.ring_discarded {
                None
            } else {
                self.ring.front().map(|e| e.seq)
            },
            next_seq: self.next_seq,
        }
    }
}

struct EventBusInner {
    next_order: u64,
    clients: BTreeMap<kore_proto::object_model::ClientId, ClientRecord>,
    /// Owned blocks from clients expired during in-band sweeps (`accept_hello`,
    /// `list_clients`), preserved until the reaper drains `sweep_expired_clients`.
    pending_disowns: Vec<(kore_proto::object_model::ClientId, BTreeSet<BlockId>)>,
    grace_period: Duration,
    max_message_bytes: usize,
}

/// Check whether an advertised client `vt_abi` string (e.g. `"libghostty-vt-1.1"`,
/// `"1.1.0"`) matches this daemon's linked libghostty-vt major.minor version.
/// `None` is treated as compatible (clients that omit `vt_abi` rely on `features`).
fn vt_abi_compatible(client_abi: Option<&str>) -> bool {
    let Some(raw) = client_abi.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let server_ver = kore_pty::vt_engine_version();
    let major_minor = |s: &str| -> Option<(u32, u32)> {
        let trimmed = s
            .strip_prefix("libghostty-vt-")
            .or_else(|| s.strip_prefix("ghostty-vt-"))
            .or_else(|| s.strip_prefix('v'))
            .unwrap_or(s);
        let mut parts = trimmed.split('.');
        let maj = parts.next()?.parse::<u32>().ok()?;
        let min_str = parts.next()?.split(|c: char| !c.is_ascii_digit()).next()?;
        let min = min_str.parse::<u32>().ok()?;
        Some((maj, min))
    };
    match (major_minor(raw), major_minor(server_ver)) {
        (Some(c), Some(s)) => c == s,
        _ => raw == server_ver,
    }
}

/// Append one event to a client's sliding-window replay ring (`EventRing`),
/// popping oldest entries while `ring_bytes + wire_len > event_backlog_max_bytes`.
/// Only marks `ring_discarded = true` if a single event alone exceeds the limit.
fn push_ring_entry(rec: &mut ClientRecord, entry: RingEntry) {
    if rec.ring_discarded {
        return;
    }
    let wire_len = entry.wire.len();
    if wire_len > rec.event_backlog_max_bytes {
        rec.ring.clear();
        rec.ring_bytes = 0;
        rec.ring_discarded = true;
        return;
    }
    while rec.ring_bytes.saturating_add(wire_len) > rec.event_backlog_max_bytes {
        if let Some(old) = rec.ring.pop_front() {
            rec.ring_bytes = rec.ring_bytes.saturating_sub(old.wire.len());
        } else {
            break;
        }
    }
    rec.ring_bytes = rec.ring_bytes.saturating_add(wire_len);
    rec.ring.push_back(entry);
}

/// Shared daemon-wide v2.1 client registry and ordered event bus.
#[derive(Clone)]
pub struct EventBus {
    inner: Arc<Mutex<EventBusInner>>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        Self::with_config(Duration::from_secs(CLIENT_GRACE_SECS), MAX_MESSAGE_BYTES)
    }

    pub fn with_config(grace_period: Duration, max_message_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(EventBusInner {
                next_order: 1,
                clients: BTreeMap::new(),
                pending_disowns: Vec::new(),
                grace_period,
                max_message_bytes,
            })),
        }
    }

    /// Process the mandatory first `ControlHello` frame on a `/ws` connection.
    ///
    /// Enforces `negotiate_api_revision`, `validate_instance_id`, `ReconnectTokens`
    /// resume + single-connection `Takeover` (`1008 resumed on another connection`),
    /// and atomically enqueues `ControlWelcome` (+ any replayed events) onto the
    /// connection's Control Lane.
    #[allow(clippy::too_many_arguments)]
    pub fn accept_hello(
        &self,
        hello: ControlHello,
        auth: &AuthContext,
        outbox: &PriorityOutbox,
        host_id: &HostId,
        node_id: &NodeId,
        boot_id: &str,
    ) -> Result<HandshakeSession, HandshakeRejected> {
        let Some(api_revision) =
            negotiate_api_revision(hello.api_revision, hello.api_min_revision)
        else {
            let reason = "no common API revision".to_string();
            outbox.close_with(close_code::POLICY, &reason);
            return Err(HandshakeRejected {
                code: close_code::POLICY,
                reason,
            });
        };

        if let Some(iid) = hello
            .client
            .as_ref()
            .and_then(|c| c.instance_id.as_deref())
        {
            if validate_instance_id(iid).is_err() {
                let reason = "bad instance_id".to_string();
                outbox.close_with(close_code::POLICY, &reason);
                return Err(HandshakeRejected {
                    code: close_code::POLICY,
                    reason,
                });
            }
        }

        let client_supports_ghostsnp = hello
            .features
            .iter()
            .any(|f| f == FEATURE_SNAPSHOT_GHOSTTY_V1)
            && vt_abi_compatible(hello.vt_abi.as_deref());

        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let expired = Self::sweep_expired_locked(&mut g);
        for (cid, principal, joined) in expired {
            Self::emit_expired_events_locked(&mut g, &cid, &principal, &joined);
        }

        let backlog_limit = outbox.event_backlog_max_bytes();
        let new_token = generate_token();
        let now_str = rfc3339_now();
        let features = vec![
            FEATURE_FEDERATION.to_string(),
            FEATURE_SNAPSHOT_GHOSTTY_V1.to_string(),
        ];

        // Match an existing client by constant-time `reconnect_token` AND identical
        // `PrincipalIdentity` (preventing cross-principal takeover).
        let matched_id = hello.reconnect_token.as_deref().and_then(|tok| {
            if tok.is_empty() || auth.identity == PrincipalIdentity::Anonymous {
                return None;
            }
            g.clients.iter().find_map(|(cid, rec)| {
                (rec.principal_identity == auth.identity && rec.tokens.accepts(tok))
                    .then(|| cid.clone())
            })
        });

        if let Some(cid) = matched_id {
            let max_msg_bytes = g.max_message_bytes as u32;
            let used_tok = hello.reconnect_token.as_deref().unwrap_or("");
            let rec = g.clients.get_mut(&cid).expect("matched client exists");
            let was_lost = rec.connection_state == ConnectionState::Lost;
            let takeover = rec.tokens.rotate(used_tok, new_token.clone());
            // One connection per client: close the prior socket BEFORE sending welcome.
            if let Some(old_outbox) = rec.active_outbox.take() {
                old_outbox.close_with(close_code::POLICY, "resumed on another connection");
            }
            let decision = decide_resume(true, hello.last_seq, Some(rec.ring_summary()));
            let replayed = matches!(decision, ResumeDecision::Resumed { replayed: true });
            let (replay_frames, next_seq_field) = if replayed {
                let last = hello.last_seq.unwrap_or(0);
                let frames: Vec<WsFrame> = rec
                    .ring
                    .iter()
                    .filter(|e| e.seq > last)
                    .map(|e| WsFrame::Text(e.wire.clone()))
                    .collect();
                (frames, Some(last + 1))
            } else {
                rec.ring.clear();
                rec.ring_bytes = 0;
                rec.ring_discarded = false;
                rec.next_seq = 1;
                (Vec::new(), None)
            };

            if let Some(info) = hello.client {
                rec.self_info = info;
            }
            rec.active_conn_id = takeover.connection;
            rec.active_outbox = Some(outbox.clone());
            rec.connection_state = ConnectionState::Connected;
            rec.connection_lost_at = None;
            rec.lost_instant = None;
            rec.event_backlog_max_bytes = backlog_limit;

            let dedup_key = input_dedup_key(
                &rec.principal_identity,
                rec.self_info.instance_id.as_deref(),
                &rec.client_id,
            );
            let welcome = ControlWelcome {
                protocol: CONTROL_PROTOCOL.into(),
                api_revision,
                api_server_revision: Some(KORE_API_REVISION),
                api_min_revision: KORE_API_MIN_REVISION,
                limits: Limits {
                    max_message_bytes: max_msg_bytes,
                    event_backlog_bytes: backlog_limit as u32,
                },
                client: WelcomeClient {
                    id: rec.client_id.clone(),
                    reconnect_token: new_token,
                    resumed: true,
                    replayed: Some(replayed),
                    next_seq: next_seq_field,
                },
                host_id: host_id.clone(),
                node_id: Some(node_id.clone()),
                boot_id: boot_id.to_string(),
                carriers: Vec::new(),
                features,
            };

            let welcome_wire = serde_json::to_string(&ServerFrame::Welcome(welcome))
                .unwrap_or_default();

            let joined_sessions: Vec<SessionId> = rec.joined.iter().cloned().collect();
            let client_info = rec.to_client_info(false);
            let conn_id = rec.active_conn_id;

            if outbox
                .send_welcome_and_replay(WsFrame::Text(welcome_wire), replay_frames)
                .is_err()
            {
                // Backlog exceeded even for replay batch: stay Lost with discarded ring.
                let rec = g.clients.get_mut(&cid).expect("exists");
                rec.active_outbox = None;
                rec.ring.clear();
                rec.ring_bytes = 0;
                rec.ring_discarded = true;
                rec.connection_state = ConnectionState::Lost;
                rec.connection_lost_at = Some(now_str);
                rec.lost_instant = Some(Instant::now());
                crate::metrics::global().inc_eventbus_dropped("backlog_overflow");
                return Err(HandshakeRejected {
                    code: close_code::POLICY,
                    reason: BACKLOG_EXCEEDED_REASON.into(),
                });
            }

            if was_lost {
                for sid in joined_sessions {
                    Self::publish_locked(
                        &mut g,
                        Event::SessionEvent(SessionEventEnvelope {
                            session_id: sid,
                            event: SessionEvent::ClientConnectionChanged(ClientConnectionPayload {
                                client_id: cid.clone(),
                                connection_state: ConnectionState::Connected,
                                connection_lost_at: None,
                            }),
                        }),
                        None,
                        None,
                    );
                }
                Self::publish_locked(
                    &mut g,
                    Event::ClientChanged(ClientPayload {
                        client: client_info,
                    }),
                    None,
                    None,
                );
            }

            return Ok(HandshakeSession {
                client_id: cid,
                conn_id,
                dedup_key,
                api_revision,
                resumed: true,
                replayed: Some(replayed),
                client_supports_ghostsnp,
            });
        }

        // Fresh client
        let cid = kore_proto::object_model::ClientId::from_uuid(mint_uuid_v7());
        let order = g.next_order;
        g.next_order += 1;
        let self_info = hello.client.unwrap_or_default();
        let dedup_key = input_dedup_key(&auth.identity, self_info.instance_id.as_deref(), &cid);
        let tokens = ReconnectTokens::new(new_token.clone());
        let conn_id = tokens.connection();
        let rec = ClientRecord {
            client_id: cid.clone(),
            order,
            principal: auth.principal.clone(),
            principal_identity: auth.identity.clone(),
            caller: auth.caller,
            share_scope: auth.share_scope.clone(),
            self_info,
            connected_at: now_str,
            connection_state: ConnectionState::Connected,
            connection_lost_at: None,
            lost_instant: None,
            tokens,
            active_conn_id: conn_id,
            active_outbox: Some(outbox.clone()),
            scope: None,
            joined: BTreeSet::new(),
            owned_blocks: BTreeSet::new(),
            next_seq: 1,
            ring: VecDeque::new(),
            ring_bytes: 0,
            ring_discarded: false,
            event_backlog_max_bytes: backlog_limit,
        };
        let client_info = rec.to_client_info(false);
        g.clients.insert(cid.clone(), rec);

        let welcome = ControlWelcome {
            protocol: CONTROL_PROTOCOL.into(),
            api_revision,
            api_server_revision: Some(KORE_API_REVISION),
            api_min_revision: KORE_API_MIN_REVISION,
            limits: Limits {
                max_message_bytes: g.max_message_bytes as u32,
                event_backlog_bytes: backlog_limit as u32,
            },
            client: WelcomeClient {
                id: cid.clone(),
                reconnect_token: new_token,
                resumed: false,
                replayed: None,
                next_seq: None,
            },
            host_id: host_id.clone(),
            node_id: Some(node_id.clone()),
            boot_id: boot_id.to_string(),
            carriers: Vec::new(),
            features,
        };
        if let Ok(wire) = serde_json::to_string(&ServerFrame::Welcome(welcome)) {
            if outbox
                .send_welcome_and_replay(WsFrame::Text(wire), Vec::new())
                .is_err()
            {
                g.clients.remove(&cid);
                crate::metrics::global().inc_eventbus_dropped("backlog_overflow");
                return Err(HandshakeRejected {
                    code: close_code::POLICY,
                    reason: BACKLOG_EXCEEDED_REASON.into(),
                });
            }
        }

        // Notify `event_scope: all` watchers of the new client.
        Self::publish_locked(
            &mut g,
            Event::ClientJoined(ClientPayload {
                client: client_info,
            }),
            None,
            None,
        );

        Ok(HandshakeSession {
            client_id: cid,
            conn_id,
            dedup_key,
            api_revision,
            resumed: false,
            replayed: None,
            client_supports_ghostsnp,
        })
    }

    /// Confirm that `conn_id` is still the active connection for `client_id`
    /// and drop any predecessor reconnect token (`ReconnectTokens::confirm`).
    ///
    /// Returns `false` if this connection was already replaced by a takeover,
    /// in which case the caller MUST stop reading frames from it immediately.
    pub fn confirm_connection(
        &self,
        client_id: &kore_proto::object_model::ClientId,
        conn_id: u64,
    ) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = g.clients.get_mut(client_id) else {
            return false;
        };
        rec.tokens.confirm(conn_id)
    }

    /// Record a WebSocket disconnect for `(client_id, conn_id)`.
    ///
    /// If `conn_id` was already superseded by a takeover, this is a no-op.
    /// Otherwise transitions the client to `ConnectionState::Lost` for the
    /// 60-second grace period (`CLIENT_GRACE_SECS`).
    pub fn on_disconnect(
        &self,
        client_id: &kore_proto::object_model::ClientId,
        conn_id: u64,
    ) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = g.clients.get_mut(client_id) else {
            return;
        };
        if rec.active_conn_id != conn_id || rec.connection_state == ConnectionState::Lost {
            return;
        }
        let now_str = rfc3339_now();
        rec.active_outbox = None;
        rec.connection_state = ConnectionState::Lost;
        rec.connection_lost_at = Some(now_str.clone());
        rec.lost_instant = Some(Instant::now());
        let joined: Vec<SessionId> = rec.joined.iter().cloned().collect();
        let client_info = rec.to_client_info(false);

        for sid in joined {
            Self::publish_locked(
                &mut g,
                Event::SessionEvent(SessionEventEnvelope {
                    session_id: sid,
                    event: SessionEvent::ClientConnectionChanged(ClientConnectionPayload {
                        client_id: client_id.clone(),
                        connection_state: ConnectionState::Lost,
                        connection_lost_at: Some(now_str.clone()),
                    }),
                }),
                None,
                None,
            );
        }
        Self::publish_locked(
            &mut g,
            Event::ClientChanged(ClientPayload {
                client: client_info,
            }),
            None,
            None,
        );
    }

    /// Track a block currently owned by `client_id` so grace-period expiry
    /// disowns it cleanly even if expired via an in-band sweep.
    pub fn record_owned_block(&self, client_id: &kore_proto::object_model::ClientId, block_id: BlockId) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = g.clients.get_mut(client_id) {
            rec.owned_blocks.insert(block_id);
        }
    }

    /// Stop tracking `block_id` as owned by `client_id`.
    pub fn remove_owned_block(&self, client_id: &kore_proto::object_model::ClientId, block_id: &BlockId) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = g.clients.get_mut(client_id) {
            rec.owned_blocks.remove(block_id);
        }
    }

    /// Expire `Lost` clients past the grace period, returning their `(client_id, owned_blocks)`
    /// (including any clients already removed by in-band sweeps) so the daemon can
    /// disown every block they still held.
    pub fn sweep_expired_clients(
        &self,
    ) -> Vec<(kore_proto::object_model::ClientId, BTreeSet<BlockId>)> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = std::mem::take(&mut g.pending_disowns);
        let now = Instant::now();
        let expired_ids: Vec<kore_proto::object_model::ClientId> = g
            .clients
            .iter()
            .filter_map(|(cid, rec)| {
                (rec.connection_state == ConnectionState::Lost
                    && rec
                        .lost_instant
                        .is_some_and(|t| now.duration_since(t) >= g.grace_period))
                .then(|| cid.clone())
            })
            .collect();
        for cid in expired_ids {
            if let Some(rec) = g.clients.remove(&cid) {
                Self::emit_expired_events_locked(&mut g, &cid, &rec.principal, &rec.joined);
                out.push((cid, rec.owned_blocks));
            }
        }
        out
    }

    fn sweep_expired_locked(
        g: &mut EventBusInner,
    ) -> Vec<(
        kore_proto::object_model::ClientId,
        Principal,
        BTreeSet<SessionId>,
    )> {
        let now = Instant::now();
        let expired_ids: Vec<kore_proto::object_model::ClientId> = g
            .clients
            .iter()
            .filter_map(|(cid, rec)| {
                (rec.connection_state == ConnectionState::Lost
                    && rec
                        .lost_instant
                        .is_some_and(|t| now.duration_since(t) >= g.grace_period))
                .then(|| cid.clone())
            })
            .collect();
        let mut out = Vec::with_capacity(expired_ids.len());
        for cid in expired_ids {
            if let Some(rec) = g.clients.remove(&cid) {
                if !rec.owned_blocks.is_empty() {
                    g.pending_disowns.push((cid.clone(), rec.owned_blocks));
                }
                out.push((cid, rec.principal, rec.joined));
            }
        }
        out
    }

    fn emit_expired_events_locked(
        g: &mut EventBusInner,
        cid: &kore_proto::object_model::ClientId,
        principal: &Principal,
        joined: &BTreeSet<SessionId>,
    ) {
        for sid in joined {
            Self::publish_locked(
                g,
                Event::SessionEvent(SessionEventEnvelope {
                    session_id: sid.clone(),
                    event: SessionEvent::ClientDisconnected(ClientDisconnectedPayload {
                        client_id: cid.clone(),
                        principal: principal.clone(),
                    }),
                }),
                None,
                None,
            );
        }
        Self::publish_locked(
            g,
            Event::ClientLeft(ClientRef {
                client_id: cid.clone(),
            }),
            None,
            None,
        );
    }

    /// Publish one event to all qualifying clients (respecting `Event::delivered_to`,
    /// `MAX_MESSAGE_BYTES` -> `event_dropped`, per-client monotonic `seq`, `EventRing`,
    /// and 8 MiB backlog overflow -> 1008 close).
    pub fn publish(
        &self,
        event: Event,
        addressee: Option<&kore_proto::object_model::ClientId>,
        call_id: Option<String>,
    ) {
        let started = Instant::now();
        let recipients = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            Self::publish_locked(&mut g, event, addressee, call_id)
        };
        crate::metrics::global().record_eventbus_publish(started.elapsed(), recipients);
    }

    /// Publish an ordered burst of broadcast events atomically under one lock so
    /// multi-event transitions (e.g. `block_created` -> `window_created` ->
    /// `active_window_changed` -> `session_view_changed`) never interleave.
    pub fn publish_batch(&self, events: impl IntoIterator<Item = Event>) {
        let started = Instant::now();
        let recipients = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut recipients = 0usize;
            for ev in events {
                recipients =
                    recipients.saturating_add(Self::publish_locked(&mut g, ev, None, None));
            }
            recipients
        };
        crate::metrics::global().record_eventbus_publish(started.elapsed(), recipients);
    }

    /// Return whether `client_id` currently has an active (non-Lost) connection.
    pub fn is_client_connected(&self, client_id: &kore_proto::object_model::ClientId) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.clients
            .get(client_id)
            .is_some_and(|r| r.connection_state == ConnectionState::Connected)
    }

    /// Remove `session_id` from every client's `joined` set without emitting
    /// `client_disconnected` (used by `session.destroy`, where `session_destroyed`
    /// is the last event about the session).
    pub fn detach_all_from_session(&self, session_id: &SessionId) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for rec in g.clients.values_mut() {
            rec.joined.remove(session_id);
        }
    }

    /// Publish one event under the bus lock and return the number of recipient
    /// deliveries fanned out (including internal `client_*` notifications emitted
    /// when a recipient overflows its backlog).
    fn publish_locked(
        g: &mut EventBusInner,
        event: Event,
        addressee: Option<&kore_proto::object_model::ClientId>,
        call_id: Option<String>,
    ) -> usize {
        let max_msg = g.max_message_bytes;
        let mut recipients = 0usize;
        let mut newly_lost: Vec<(
            kore_proto::object_model::ClientId,
            Vec<SessionId>,
            ClientInfo,
            String,
        )> = Vec::new();

        for rec in g.clients.values_mut() {
            if !event.delivered_to(addressee, &rec.receiver()) {
                continue;
            }
            recipients += 1;
            let seq = rec.next_seq;
            rec.next_seq = rec.next_seq.saturating_add(1);

            let mut eff_event = event.clone();
            let mut wire = serde_json::to_string(&ServerFrame::Event(EventFrame {
                seq,
                payload: eff_event.clone(),
            }))
            .unwrap_or_default();

            if wire.len() > max_msg {
                crate::metrics::global().inc_eventbus_dropped("oversize");
                eff_event = eff_event.dropped(wire.len() as u64);
                wire = serde_json::to_string(&ServerFrame::Event(EventFrame {
                    seq,
                    payload: eff_event.clone(),
                }))
                .unwrap_or_default();
            }

            if rec.connection_state == ConnectionState::Lost {
                push_ring_entry(
                    rec,
                    RingEntry {
                        seq,
                        wire,
                        event: eff_event,
                        call_id: call_id.clone(),
                    },
                );
                continue;
            }

            // Connected client: enqueue onto Control Lane first; if it overflows
            // `event_backlog_max_bytes`, outbox closes with 1008 and client enters
            // Lost grace period with a discarded replay ring (`replayed: false`).
            if let Some(ref outbox) = rec.active_outbox {
                match outbox.send_control(WsFrame::Text(wire.clone())) {
                    Ok(()) => {
                        push_ring_entry(
                            rec,
                            RingEntry {
                                seq,
                                wire,
                                event: eff_event,
                                call_id: call_id.clone(),
                            },
                        );
                    }
                    Err(ControlSendError::BacklogExceeded) => {
                        crate::metrics::global().inc_eventbus_dropped("backlog_overflow");
                        let now_str = rfc3339_now();
                        rec.active_outbox = None;
                        rec.ring.clear();
                        rec.ring_bytes = 0;
                        rec.ring_discarded = true;
                        rec.connection_state = ConnectionState::Lost;
                        rec.connection_lost_at = Some(now_str.clone());
                        rec.lost_instant = Some(Instant::now());
                        newly_lost.push((
                            rec.client_id.clone(),
                            rec.joined.iter().cloned().collect(),
                            rec.to_client_info(false),
                            now_str,
                        ));
                    }
                    Err(ControlSendError::Closed) => {
                        // Outbox already closed; keep sliding-window ring intact while
                        // waiting for on_disconnect.
                        push_ring_entry(
                            rec,
                            RingEntry {
                                seq,
                                wire,
                                event: eff_event,
                                call_id: call_id.clone(),
                            },
                        );
                    }
                }
            }
        }

        for (cid, joined, info, lost_at) in newly_lost {
            for sid in joined {
                recipients = recipients.saturating_add(Self::publish_locked(
                    g,
                    Event::SessionEvent(SessionEventEnvelope {
                        session_id: sid,
                        event: SessionEvent::ClientConnectionChanged(ClientConnectionPayload {
                            client_id: cid.clone(),
                            connection_state: ConnectionState::Lost,
                            connection_lost_at: Some(lost_at.clone()),
                        }),
                    }),
                    None,
                    None,
                ));
            }
            recipients = recipients.saturating_add(Self::publish_locked(
                g,
                Event::ClientChanged(ClientPayload { client: info }),
                None,
                None,
            ));
        }
        recipients
    }

    /// Replace a `client_*_requested` event in a lost client's replay ring at its
    /// exact `seq` with `event_dropped { reason: "call_ended" }` (`Event::call_ended`).
    pub fn mark_call_ended(
        &self,
        client_id: &kore_proto::object_model::ClientId,
        call_id: &str,
    ) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = g.clients.get_mut(client_id) else {
            return false;
        };
        let mut replaced = false;
        for entry in &mut rec.ring {
            if entry.call_id.as_deref() == Some(call_id) {
                if let Some(tombstone) = entry.event.call_ended() {
                    let old_len = entry.wire.len();
                    let new_wire = serde_json::to_string(&ServerFrame::Event(EventFrame {
                        seq: entry.seq,
                        payload: tombstone.clone(),
                    }))
                    .unwrap_or_default();
                    let new_len = new_wire.len();
                    rec.ring_bytes = rec.ring_bytes.saturating_sub(old_len).saturating_add(new_len);
                    entry.event = tombstone;
                    entry.wire = new_wire;
                    entry.call_id = None;
                    replaced = true;
                }
            }
        }
        replaced
    }

    /// Atomically capture the client's last queued `seq` and push `ResponseFrame`
    /// onto its Control Lane (only if `conn_id` is still the active connection).
    ///
    /// Call while holding `ModelStore::store_lock` for object-model reads/writes
    /// to uphold Ordering Rule 2.
    pub fn send_response(
        &self,
        client_id: &kore_proto::object_model::ClientId,
        conn_id: u64,
        request_id: String,
        outcome: Result<Value, RpcError>,
    ) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = g.clients.get_mut(client_id) else {
            return;
        };
        if rec.active_conn_id != conn_id || rec.connection_state == ConnectionState::Lost {
            return;
        }
        let seq = rec.last_seq();
        let frame = match outcome {
            Ok(payload) => ResponseFrame {
                id: request_id,
                seq,
                payload: Some(payload),
                error: None,
            },
            Err(error) => ResponseFrame {
                id: request_id,
                seq,
                payload: None,
                error: Some(error),
            },
        };
        let Ok(wire) = serde_json::to_string(&ServerFrame::Response(frame)) else {
            return;
        };
        if let Some(ref outbox) = rec.active_outbox {
            if outbox.send_control(WsFrame::Text(wire)) == Err(ControlSendError::BacklogExceeded) {
                crate::metrics::global().inc_eventbus_dropped("backlog_overflow");
                let now_str = rfc3339_now();
                rec.active_outbox = None;
                rec.ring.clear();
                rec.ring_bytes = 0;
                rec.ring_discarded = true;
                rec.connection_state = ConnectionState::Lost;
                rec.connection_lost_at = Some(now_str.clone());
                rec.lost_instant = Some(Instant::now());
                let cid = rec.client_id.clone();
                let joined: Vec<SessionId> = rec.joined.iter().cloned().collect();
                let info = rec.to_client_info(false);
                for sid in joined {
                    Self::publish_locked(
                        &mut g,
                        Event::SessionEvent(SessionEventEnvelope {
                            session_id: sid,
                            event: SessionEvent::ClientConnectionChanged(ClientConnectionPayload {
                                client_id: cid.clone(),
                                connection_state: ConnectionState::Lost,
                                connection_lost_at: Some(now_str.clone()),
                            }),
                        }),
                        None,
                        None,
                    );
                }
                Self::publish_locked(
                    &mut g,
                    Event::ClientChanged(ClientPayload { client: info }),
                    None,
                    None,
                );
            }
        }
    }

    /// Return attachment state `(has_attach_all, joined_session)` for `client_id`.
    pub fn attachment_state(
        &self,
        client_id: &kore_proto::object_model::ClientId,
        session_id: Option<&SessionId>,
    ) -> (bool, bool) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = g.clients.get(client_id) else {
            return (false, false);
        };
        let has_scope = rec.scope.is_some();
        let is_joined = session_id.is_some_and(|sid| rec.joined.contains(sid));
        (has_scope, is_joined)
    }

    /// Join `client_id` to `session_id` (idempotent). Emits `client_connected`
    /// if newly joined and returns `true` when newly joined.
    pub fn join_session(
        &self,
        client_id: &kore_proto::object_model::ClientId,
        session_id: &SessionId,
    ) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = g.clients.get_mut(client_id) else {
            return false;
        };
        if !rec.joined.insert(session_id.clone()) {
            return false;
        }
        let principal = rec.principal.clone();
        let connected_at = rec.connected_at.clone();
        let info = rec.to_client_info(false);
        Self::publish_locked(
            &mut g,
            Event::SessionEvent(SessionEventEnvelope {
                session_id: session_id.clone(),
                event: SessionEvent::ClientConnected(
                    kore_proto::object_model::ClientConnectedPayload {
                        client_id: client_id.clone(),
                        principal,
                        connected_at,
                    },
                ),
            }),
            None,
            None,
        );
        Self::publish_locked(
            &mut g,
            Event::ClientChanged(ClientPayload { client: info }),
            None,
            None,
        );
        true
    }

    /// Leave `session_id` (idempotent). Emits `client_disconnected` if the client was joined.
    pub fn leave_session(
        &self,
        client_id: &kore_proto::object_model::ClientId,
        session_id: &SessionId,
    ) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = g.clients.get_mut(client_id) else {
            return false;
        };
        if !rec.joined.remove(session_id) {
            return false;
        }
        let principal = rec.principal.clone();
        let info = rec.to_client_info(false);
        Self::publish_locked(
            &mut g,
            Event::SessionEvent(SessionEventEnvelope {
                session_id: session_id.clone(),
                event: SessionEvent::ClientDisconnected(ClientDisconnectedPayload {
                    client_id: client_id.clone(),
                    principal,
                }),
            }),
            None,
            None,
        );
        Self::publish_locked(
            &mut g,
            Event::ClientChanged(ClientPayload { client: info }),
            None,
            None,
        );
        true
    }

    /// Set or replace `client_id`'s `attach_all` `EventScope`.
    pub fn set_event_scope(
        &self,
        client_id: &kore_proto::object_model::ClientId,
        scope: EventScope,
    ) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = g.clients.get_mut(client_id) {
            rec.scope = Some(scope);
        }
    }

    /// Update a client's label (`client.set_label`) and emit `client_changed`.
    pub fn set_client_label(
        &self,
        client_id: &kore_proto::object_model::ClientId,
        label: String,
    ) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = g.clients.get_mut(client_id) else {
            return false;
        };
        rec.self_info.label = if label.is_empty() { None } else { Some(label) };
        let info = rec.to_client_info(false);
        Self::publish_locked(
            &mut g,
            Event::ClientChanged(ClientPayload { client: info }),
            None,
            None,
        );
        true
    }

    /// List clients joined to `session_id` (in connect/attach order; `attach_all`
    /// non-joined clients are NOT listed per `rex-api/session.attach_all.txt`).
    pub fn list_session_clients(&self, session_id: &SessionId) -> Vec<ClientInfo> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut matched: Vec<&ClientRecord> = g
            .clients
            .values()
            .filter(|rec| rec.joined.contains(session_id))
            .collect();
        matched.sort_by_key(|r| r.order);
        matched
            .into_iter()
            .map(|r| r.to_client_info(false))
            .collect()
    }

    /// List all clients (filtered by optional `kinds` and `session_id`), including `session_ids`.
    pub fn list_clients(
        &self,
        kinds: &[ClientKind],
        session_id: Option<&SessionId>,
    ) -> Vec<ClientInfo> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let expired = Self::sweep_expired_locked(&mut g);
        for (cid, principal, joined) in expired {
            Self::emit_expired_events_locked(&mut g, &cid, &principal, &joined);
        }
        let mut matched: Vec<&ClientRecord> = g
            .clients
            .values()
            .filter(|rec| {
                if !kinds.is_empty() {
                    let Some(k) = rec.self_info.kind else {
                        return false;
                    };
                    if !kinds.contains(&k) {
                        return false;
                    }
                }
                if let Some(sid) = session_id {
                    if !rec.joined.contains(sid) {
                        return false;
                    }
                }
                true
            })
            .collect();
        matched.sort_by_key(|r| r.order);
        matched
            .into_iter()
            .map(|r| r.to_client_info(true))
            .collect()
    }

    /// Inspect a single client by `client_id`.
    pub fn inspect_client(
        &self,
        client_id: &kore_proto::object_model::ClientId,
    ) -> Option<ClientInfo> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.clients.get(client_id).map(|r| r.to_client_info(true))
    }

    /// Count currently registered clients (connected or in grace period).
    pub fn client_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clients
            .len()
    }

    /// Return the `CallerKind` of a registered client (if present).
    pub fn client_caller(
        &self,
        client_id: &kore_proto::object_model::ClientId,
    ) -> Option<CallerKind> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clients
            .get(client_id)
            .map(|r| r.caller)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::object_model::{
        BlockEventPayload, ClientPerformRequestedPayload, HostsChangedPayload,
        SessionCreatedPayload, SessionSummary, DROP_REASON_CALL_ENDED,
    };

    fn test_ids() -> (HostId, NodeId) {
        (
            HostId("00000000-0000-4000-8000-000000000001".into()),
            NodeId("01960000-0000-7000-8000-000000000001".into()),
        )
    }

    async fn recv_server_frame(rx: &mut crate::ws::outbox::OutboxReceiver) -> ServerFrame {
        match rx.recv().await.expect("expected frame") {
            WsFrame::Text(s) => serde_json::from_str(&s).expect("valid ServerFrame"),
            other => panic!("expected Text ServerFrame, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn handshake_rejects_bad_revision_and_bad_instance_id_with_1008() {
        let bus = EventBus::new();
        let auth = AuthContext::local_current_user(None);
        let (hid, nid) = test_ids();

        // Incompatible API revision
        let (tx1, mut rx1) = PriorityOutbox::new();
        let bad_rev = ControlHello {
            api_revision: Some(99),
            api_min_revision: Some(2),
            ..Default::default()
        };
        let err = bus
            .accept_hello(bad_rev, &auth, &tx1, &hid, &nid, "boot_1")
            .unwrap_err();
        assert_eq!(err.code, close_code::POLICY);
        assert_eq!(
            rx1.recv().await,
            Some(WsFrame::Close {
                code: 1008,
                reason: "no common API revision".into(),
            })
        );

        // Bad instance_id (control character)
        let (tx2, mut rx2) = PriorityOutbox::new();
        let bad_iid = ControlHello {
            client: Some(ClientSelfInfo {
                instance_id: Some("bad\nid".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let err = bus
            .accept_hello(bad_iid, &auth, &tx2, &hid, &nid, "boot_1")
            .unwrap_err();
        assert_eq!(err.code, close_code::POLICY);
        assert_eq!(
            rx2.recv().await,
            Some(WsFrame::Close {
                code: 1008,
                reason: "bad instance_id".into(),
            })
        );
    }

    #[tokio::test]
    async fn takeover_closes_prior_conn_1008_and_replays_ring_with_lost_welcome_tolerance() {
        let bus = EventBus::new();
        let auth = AuthContext::local_current_user(None);
        let (hid, nid) = test_ids();

        let (tx1, mut rx1) = PriorityOutbox::new();
        let hs1 = bus
            .accept_hello(
                ControlHello {
                    api_revision: Some(1),
                    client: Some(ClientSelfInfo {
                        kind: Some(ClientKind::App),
                        instance_id: Some("tab-1".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                &auth,
                &tx1,
                &hid,
                &nid,
                "boot_1",
            )
            .unwrap();
        assert!(!hs1.resumed);
        let tok1 = match recv_server_frame(&mut rx1).await {
            ServerFrame::Welcome(w) => {
                assert_eq!(w.protocol, CONTROL_PROTOCOL);
                assert!(!w.client.resumed);
                w.client.reconnect_token
            }
            other => panic!("expected welcome, got {other:?}"),
        };

        // Attach_all so events flow
        bus.set_event_scope(&hs1.client_id, EventScope::All);
        bus.publish(
            Event::HostsChanged(HostsChangedPayload { hash: "h1".into() }),
            None,
            None,
        );
        bus.publish(
            Event::HostsChanged(HostsChangedPayload { hash: "h2".into() }),
            None,
            None,
        );
        // Client 1 reads seq 1 only (seq 2 is still in flight / missed)
        let ev1 = recv_server_frame(&mut rx1).await;
        assert!(matches!(ev1, ServerFrame::Event(EventFrame { seq: 1, .. })));

        // Reconnect WITH tok1 while conn 1 is STILL OPEN -> Takeover closes conn 1 with 1008!
        let (tx2, mut rx2) = PriorityOutbox::new();
        let hs2 = bus
            .accept_hello(
                ControlHello {
                    reconnect_token: Some(tok1.clone()),
                    last_seq: Some(1),
                    ..Default::default()
                },
                &auth,
                &tx2,
                &hid,
                &nid,
                "boot_1",
            )
            .unwrap();
        assert_eq!(hs2.client_id, hs1.client_id);
        assert!(hs2.resumed);
        assert_eq!(hs2.replayed, Some(true));
        // Conn 1 immediately receives 1008 resumed on another connection!
        assert_eq!(
            rx1.recv().await,
            Some(WsFrame::Close {
                code: 1008,
                reason: "resumed on another connection".into(),
            })
        );
        // Conn 1 can no longer confirm
        assert!(!bus.confirm_connection(&hs1.client_id, hs1.conn_id));

        // Conn 2 receives welcome(resumed=true, replayed=true, next_seq=2) + replayed seq=2
        let tok2 = match recv_server_frame(&mut rx2).await {
            ServerFrame::Welcome(w) => {
                assert!(w.client.resumed);
                assert_eq!(w.client.replayed, Some(true));
                assert_eq!(w.client.next_seq, Some(2));
                w.client.reconnect_token
            }
            other => panic!("expected welcome, got {other:?}"),
        };
        let replayed = recv_server_frame(&mut rx2).await;
        assert!(matches!(
            replayed,
            ServerFrame::Event(EventFrame { seq: 2, .. })
        ));

        // Lost-welcome tolerance: BEFORE conn 2 confirms, tok1 is still valid!
        let (tx3, mut rx3) = PriorityOutbox::new();
        let hs3 = bus
            .accept_hello(
                ControlHello {
                    reconnect_token: Some(tok1.clone()),
                    last_seq: Some(1),
                    ..Default::default()
                },
                &auth,
                &tx3,
                &hid,
                &nid,
                "boot_1",
            )
            .unwrap();
        assert_eq!(hs3.client_id, hs1.client_id);
        assert!(hs3.resumed);
        let _w3 = recv_server_frame(&mut rx3).await;
        let _r3 = recv_server_frame(&mut rx3).await;

        // Now conn 3 confirms by sending a frame -> predecessor tok1 stops working!
        assert!(bus.confirm_connection(&hs3.client_id, hs3.conn_id));
        let (tx4, mut rx4) = PriorityOutbox::new();
        let hs4 = bus
            .accept_hello(
                ControlHello {
                    reconnect_token: Some(tok1),
                    last_seq: Some(2),
                    ..Default::default()
                },
                &auth,
                &tx4,
                &hid,
                &nid,
                "boot_1",
            )
            .unwrap();
        assert_ne!(hs4.client_id, hs1.client_id, "confirmed predecessor token must mint a fresh client");
        assert!(!hs4.resumed);
        let _ = recv_server_frame(&mut rx4).await;
        let _ = tok2;
    }

    #[tokio::test]
    async fn backlog_overflow_closes_1008_and_forces_bootstrap_on_resume() {
        let bus = EventBus::new();
        let auth = AuthContext::local_current_user(None);
        let (hid, nid) = test_ids();

        // Small 600-byte backlog limit to trigger overflow deterministically
        let (tx1, mut rx1) = PriorityOutbox::with_backlog_limit(600);
        let hs1 = bus
            .accept_hello(ControlHello::default(), &auth, &tx1, &hid, &nid, "boot_1")
            .unwrap();
        let tok1 = match recv_server_frame(&mut rx1).await {
            ServerFrame::Welcome(w) => w.client.reconnect_token,
            other => panic!("expected welcome, got {other:?}"),
        };
        bus.set_event_scope(&hs1.client_id, EventScope::All);

        // Don't drain rx1; flood events past 600 bytes -> 1008 close!
        for i in 0..20 {
            bus.publish(
                Event::SessionCreated(SessionCreatedPayload {
                    session: SessionSummary {
                        session_id: SessionId::new(format!("session:{i:08x}")),
                        label: "x".repeat(60),
                    },
                }),
                None,
                None,
            );
        }
        assert_eq!(
            rx1.recv().await,
            Some(WsFrame::Close {
                code: 1008,
                reason: "event backlog exceeded".into(),
            })
        );

        // Resuming within grace period keeps client_id, but replayed=false and seq restarts at 1!
        let (tx2, mut rx2) = PriorityOutbox::new();
        let hs2 = bus
            .accept_hello(
                ControlHello {
                    reconnect_token: Some(tok1),
                    last_seq: Some(1),
                    ..Default::default()
                },
                &auth,
                &tx2,
                &hid,
                &nid,
                "boot_1",
            )
            .unwrap();
        assert_eq!(hs2.client_id, hs1.client_id);
        assert!(hs2.resumed);
        assert_eq!(hs2.replayed, Some(false));
        let w2 = recv_server_frame(&mut rx2).await;
        assert!(matches!(
            w2,
            ServerFrame::Welcome(ControlWelcome {
                client: WelcomeClient {
                    resumed: true,
                    replayed: Some(false),
                    next_seq: None,
                    ..
                },
                ..
            })
        ));
        // Next event after replayed:false starts at seq 1!
        bus.publish(
            Event::HostsChanged(HostsChangedPayload { hash: "after".into() }),
            None,
            None,
        );
        // Note: ClientChanged(Connected) may have taken seq 1; verify gapless starting at 1.
        let first = recv_server_frame(&mut rx2).await;
        assert!(matches!(first, ServerFrame::Event(EventFrame { seq: 1, .. })));
    }

    #[tokio::test]
    async fn oversized_event_becomes_event_dropped_and_call_ended_tombstone_works() {
        let bus = EventBus::with_config(Duration::from_secs(60), 256);
        let auth = AuthContext::local_current_user(None);
        let (hid, nid) = test_ids();

        let (tx, mut rx) = PriorityOutbox::new();
        let hs = bus
            .accept_hello(ControlHello::default(), &auth, &tx, &hid, &nid, "boot_1")
            .unwrap();
        let tok = match recv_server_frame(&mut rx).await {
            ServerFrame::Welcome(w) => w.client.reconnect_token,
            other => panic!("expected welcome, got {other:?}"),
        };
        bus.set_event_scope(&hs.client_id, EventScope::All);

        // Emit oversized event (> 256 bytes) -> replaced by event_dropped at seq 1
        bus.publish(
            Event::SessionCreated(SessionCreatedPayload {
                session: SessionSummary {
                    session_id: SessionId::new("session:abcd1234"),
                    label: "A".repeat(400),
                },
            }),
            None,
            None,
        );
        match recv_server_frame(&mut rx).await {
            ServerFrame::Event(EventFrame {
                seq: 1,
                payload: Event::EventDropped(d),
            }) => {
                assert_eq!(d.event_type, "session_created");
                assert_eq!(d.session_id.as_ref().map(|s| s.as_str()), Some("session:abcd1234"));
                assert!(d.size_bytes > 256);
            }
            other => panic!("expected event_dropped at seq 1, got {other:?}"),
        }

        // Disconnect client, emit addressed ClientPerformRequested (seq 2), mark call_ended,
        // then resume from last_seq=1 -> replays tombstone with reason="call_ended" at seq 2!
        bus.on_disconnect(&hs.client_id, hs.conn_id);
        bus.publish(
            Event::ClientPerformRequested(ClientPerformRequestedPayload {
                call_id: "call-99".into(),
                action: "open".into(),
                args: None,
                origin: None,
                session_id: None,
                block_id: None,
                requested_by: hs.client_id.clone(),
                timeout_ms: 1000,
            }),
            Some(&hs.client_id),
            Some("call-99".into()),
        );
        assert!(bus.mark_call_ended(&hs.client_id, "call-99"));

        let (tx2, mut rx2) = PriorityOutbox::new();
        let _hs2 = bus
            .accept_hello(
                ControlHello {
                    reconnect_token: Some(tok),
                    last_seq: Some(1),
                    ..Default::default()
                },
                &auth,
                &tx2,
                &hid,
                &nid,
                "boot_1",
            )
            .unwrap();
        let _ = recv_server_frame(&mut rx2).await; // welcome
        // seq 2 is ClientChanged(Lost), seq 3 is call_ended tombstone
        let mut saw_tombstone = false;
        for _ in 0..3 {
            if let Ok(Some(WsFrame::Text(s))) =
                tokio::time::timeout(Duration::from_millis(50), rx2.recv()).await
            {
                if let Ok(ServerFrame::Event(EventFrame {
                    payload: Event::EventDropped(d),
                    ..
                })) = serde_json::from_str::<ServerFrame>(&s)
                {
                    if d.reason.as_deref() == Some(DROP_REASON_CALL_ENDED) {
                        assert_eq!(d.event_type, "client_perform_requested");
                        saw_tombstone = true;
                    }
                }
            }
        }
        assert!(saw_tombstone, "expected call_ended tombstone in replay");
    }

    #[tokio::test]
    async fn share_principal_only_receives_shared_session_and_shared_block_events() {
        let bus = EventBus::new();
        let (hid, nid) = test_ids();
        let s_shared = SessionId::new("session:11111111");
        let s_other = SessionId::new("session:22222222");
        let b_shared = BlockId::new("block:aaaa1111");
        let b_other = BlockId::new("block:bbbb2222");

        let share_auth = AuthContext::share_for("sh_1".into(), s_shared.clone(), b_shared.clone());
        let (tx, mut rx) = PriorityOutbox::new();
        let hs = bus
            .accept_hello(ControlHello::default(), &share_auth, &tx, &hid, &nid, "boot_1")
            .unwrap();
        let _ = recv_server_frame(&mut rx).await; // welcome
        bus.join_session(&hs.client_id, &s_shared);

        // Emit forbidden events: hosts_changed, other session, other block_event
        bus.publish(
            Event::HostsChanged(HostsChangedPayload { hash: "h".into() }),
            None,
            None,
        );
        bus.publish(
            Event::SessionEvent(SessionEventEnvelope {
                session_id: s_other,
                event: SessionEvent::BlockEvent(BlockEventPayload {
                    block_id: b_shared.clone(),
                    creator_name: "kore.terminal".into(),
                    name: "bell".into(),
                    payload: serde_json::json!({}),
                }),
            }),
            None,
            None,
        );
        bus.publish(
            Event::SessionEvent(SessionEventEnvelope {
                session_id: s_shared.clone(),
                event: SessionEvent::BlockEvent(BlockEventPayload {
                    block_id: b_other,
                    creator_name: "kore.terminal".into(),
                    name: "bell".into(),
                    payload: serde_json::json!({}),
                }),
            }),
            None,
            None,
        );
        // Emit allowed shared block event -> MUST arrive as seq 1!
        bus.publish(
            Event::SessionEvent(SessionEventEnvelope {
                session_id: s_shared,
                event: SessionEvent::BlockEvent(BlockEventPayload {
                    block_id: b_shared.clone(),
                    creator_name: "kore.terminal".into(),
                    name: "bell".into(),
                    payload: serde_json::json!({}),
                }),
            }),
            None,
            None,
        );
        match recv_server_frame(&mut rx).await {
            ServerFrame::Event(EventFrame {
                seq: 1,
                payload:
                    Event::SessionEvent(SessionEventEnvelope {
                        event: SessionEvent::BlockEvent(be),
                        ..
                    }),
            }) => {
                assert_eq!(be.block_id, b_shared);
            }
            other => panic!("expected shared block_event at seq 1, got {other:?}"),
        }
    }

    fn counters_snapshot() -> Value {
        crate::metrics::global().render_json(&[], &[])["counters"].clone()
    }

    fn publish_hist_count() -> u64 {
        crate::metrics::global().render_json(&[], &[])["histograms"]
            ["kore_eventbus_publish_duration_seconds"]["count"]
            .as_u64()
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn publish_instruments_latency_recipients_and_oversize_drops() {
        let bus = EventBus::with_config(Duration::from_secs(60), 256);
        let auth = AuthContext::local_current_user(None);
        let (hid, nid) = test_ids();

        let (tx, mut rx) = PriorityOutbox::new();
        let hs = bus
            .accept_hello(ControlHello::default(), &auth, &tx, &hid, &nid, "boot_1")
            .unwrap();
        let _ = recv_server_frame(&mut rx).await; // welcome
        bus.set_event_scope(&hs.client_id, EventScope::All);

        let before = counters_snapshot();
        let publish_before = before["kore_eventbus_publish_total"].as_u64().unwrap_or(0);
        let recipients_before = before["kore_eventbus_publish_recipients_total"]
            .as_u64()
            .unwrap_or(0);
        let oversize_before = before["kore_eventbus_dropped_total"]["reason"]["oversize"]
            .as_u64()
            .unwrap_or(0);
        let hist_before = publish_hist_count();

        bus.publish(
            Event::HostsChanged(HostsChangedPayload { hash: "ok".into() }),
            None,
            None,
        );
        bus.publish(
            Event::SessionCreated(SessionCreatedPayload {
                session: SessionSummary {
                    session_id: SessionId::new("session:abcd1234"),
                    label: "A".repeat(400),
                },
            }),
            None,
            None,
        );

        let after = counters_snapshot();
        assert!(
            after["kore_eventbus_publish_total"].as_u64().unwrap_or(0) >= publish_before + 2,
            "every publish() call must be counted"
        );
        assert!(
            after["kore_eventbus_publish_recipients_total"]
                .as_u64()
                .unwrap_or(0)
                >= recipients_before + 2,
            "each delivered event must count one recipient"
        );
        assert!(
            publish_hist_count() >= hist_before + 2,
            "publish duration histogram must record every publish"
        );
        assert!(
            after["kore_eventbus_dropped_total"]["reason"]["oversize"]
                .as_u64()
                .unwrap_or(0)
                >= oversize_before + 1,
            "oversized event replaced by event_dropped must increment reason=oversize"
        );
    }

    #[tokio::test]
    async fn publish_batch_instruments_once_and_backlog_overflow_increments_dropped() {
        let bus = EventBus::new();
        let auth = AuthContext::local_current_user(None);
        let (hid, nid) = test_ids();

        // Small 600-byte backlog so the flood below deterministically overflows.
        let (tx1, mut rx1) = PriorityOutbox::with_backlog_limit(600);
        let hs1 = bus
            .accept_hello(ControlHello::default(), &auth, &tx1, &hid, &nid, "boot_1")
            .unwrap();
        let _ = recv_server_frame(&mut rx1).await; // welcome
        bus.set_event_scope(&hs1.client_id, EventScope::All);

        let before = counters_snapshot();
        let publish_before = before["kore_eventbus_publish_total"].as_u64().unwrap_or(0);
        let recipients_before = before["kore_eventbus_publish_recipients_total"]
            .as_u64()
            .unwrap_or(0);

        bus.publish_batch([
            Event::HostsChanged(HostsChangedPayload { hash: "a".into() }),
            Event::HostsChanged(HostsChangedPayload { hash: "b".into() }),
        ]);
        let after = counters_snapshot();
        assert!(
            after["kore_eventbus_publish_total"].as_u64().unwrap_or(0) >= publish_before + 1,
            "publish_batch must record one publish operation"
        );
        assert!(
            after["kore_eventbus_publish_recipients_total"]
                .as_u64()
                .unwrap_or(0)
                >= recipients_before + 2,
            "publish_batch recipients must sum deliveries across its events"
        );

        // Backlog overflow closes with 1008 and counts eventbus_dropped{reason="backlog_overflow"}.
        let before_overflow = counters_snapshot();
        let backlog_before = before_overflow["kore_eventbus_dropped_total"]["reason"]
            ["backlog_overflow"]
            .as_u64()
            .unwrap_or(0);
        for i in 0..20 {
            bus.publish(
                Event::SessionCreated(SessionCreatedPayload {
                    session: SessionSummary {
                        session_id: SessionId::new(format!("session:{i:08x}")),
                        label: "x".repeat(60),
                    },
                }),
                None,
                None,
            );
        }
        assert_eq!(
            rx1.recv().await,
            Some(WsFrame::Close {
                code: 1008,
                reason: BACKLOG_EXCEEDED_REASON.into(),
            })
        );
        let after_overflow = counters_snapshot();
        assert!(
            after_overflow["kore_eventbus_dropped_total"]["reason"]["backlog_overflow"]
                .as_u64()
                .unwrap_or(0)
                >= backlog_before + 1,
            "client backlog overflow closing 1008 must increment reason=backlog_overflow"
        );
    }
}
