use kore_proto::object_model::{canonical_terminal_name, is_terminal_block, is_terminal_creator,
    parse_payload, Access, AttachAllRequest, AttachedSession, BlockCreatorListResponse,
    BlockEntity, BlockId, BlockListing, BlockOwnersResponse, BlockRequest, BlockView,
    BootstrapRequest, BootstrapResponse, CallerKind, ClientActionInfo, ClientInspectRequest,
    ClientInspectResponse, ClientListRequest, ClientReplyRequest, ClientSetLabelRequest,
    ConfigReloadResponse, ConfigStatus, DataConnectRequest, DataConnectResponse, DataTicket,
    DescribeBlockResponse, DisownBlockRequest, Empty, ErrorCode, Event, HostsChangedPayload,
    HostsPutRequest, HostsRemoveRequest, KeymapChangedPayload, ListBlocksResponse,
    ListClientsResponse, Listener, MethodSpec, ObjectModelStore, OwnBlockRequest, OwnMode,
    Placement, RpcError, ServerStatus, ServerStopRequest, ServerVersion, ServerWhoami,
    SessionAttachResponse, SessionId, SessionListResponse, SessionRequest, SessionSummary,
    TargetCompleteRequest, TargetResolveRequest, BOOTSTRAP_DATA_TICKET_KINDS_MAX, BROWSER_CREATOR,
    CLIENT_LABEL_MAX_BYTES, FILE_CREATOR, KORE_API_MIN_REVISION, KORE_API_REVISION};
use kore_proto::{platform_string, APP_VERSION, BUILD_COMMIT, BUILD_DIRTY, BUILD_TIME};
use serde_json::{json, Value};
use crate::api::net::default_daemon_addrs;
use crate::api::schema::{all_block_creators, browser_block_creator, build_help_all,
    file_block_creator, server_block_action_infos, terminal_block_api, tunnel_block_creator,
    TUNNEL_CREATOR, TUNNEL_LISTEN_FLAVOR};
use crate::auth::AuthContext;
use crate::data_stream::{DataTicketKind, DATA_SUBPROTOCOL_BYTES_V1};
use crate::event_bus::unix_secs_to_rfc3339;
use crate::keymap::KeyLayer;
use crate::server::DaemonState;
use crate::target::{complete_targets, resolve_targets};
use super::input::parse_reply_error_code;
use super::{RpcOrigin, check_session_and_attach, check_share_scope_fields, to_json};

fn build_server_status(
    st: &DaemonState,
    store: &ObjectModelStore,
    foreign_count: u64,
    is_share: bool,
) -> ServerStatus {
    let mut listeners = Vec::new();
    if !is_share {
        let sock = st.runtime_dir.join("daemon.sock");
        listeners.push(Listener {
            endpoint: format!("unix://{}", sock.display()),
            transport: "unix".into(),
            addresses: vec![sock.display().to_string()],
            admission: Some("peer_uid".into()),
            primary: Some(true),
        });
        if st.bind_port > 0 {
            let scheme = if st.tls_enabled { "https" } else { "http" };
            listeners.push(Listener {
                endpoint: format!("{scheme}://{}:{}", st.self_ip, st.bind_port),
                transport: if st.tls_enabled { "tls".into() } else { "tcp".into() },
                addresses: vec![format!("{}:{}", st.self_ip, st.bind_port)],
                admission: Some("bearer_token".into()),
                primary: Some(false),
            });
        }
    }
    ServerStatus {
        pid: if is_share { 0 } else { std::process::id() as i64 },
        instance_id: st.identity.node_id.0.clone(),
        host_id: st.identity.host_id.clone(),
        started_at: unix_secs_to_rfc3339(st.started_epoch),
        exit_empty: false,
        session_count: if is_share { 1 } else { store.sessions.len() as u64 },
        config: ConfigStatus {
            generation: st.runtime.config_generation(),
            hash: st.hosts_store.hash(),
        },
        api_revision: Some(KORE_API_REVISION),
        api_min_revision: Some(KORE_API_MIN_REVISION),
        listeners,
        tailscale: None,
        pairing: if is_share { None } else { Some(st.pairing.status_json()) },
        version: Some(APP_VERSION.to_string()),
        boot_id: Some(st.boot_id.clone()),
        node_id: Some(st.identity.node_id.clone()),
        foreign_blocks: if is_share { None } else { (foreign_count > 0).then_some(foreign_count) },
    }
}

fn build_session_view(
    st: &DaemonState,
    store: &ObjectModelStore,
    session_id: &SessionId,
    share_scope: Option<&crate::auth::OwnedShareScope>,
) -> Result<kore_proto::object_model::SessionView, RpcError> {
    let sess = store
        .sessions
        .iter()
        .find(|s| &s.session_id == session_id)
        .ok_or_else(|| {
            RpcError::new(ErrorCode::SessionNotFound, format!("no session {session_id}"))
        })?;
    let view = sess.view(&|bid| {
        if let Some(b) = store.block(bid) {
            let mut bv = block_entity_to_view(st, store, b);
            if let Some(sh) = share_scope {
                if &sh.block_id != bid {
                    bv.panel_config = None;
                }
            }
            bv
        } else {
            BlockView {
                block_id: bid.clone(),
                ..BlockView::default()
            }
        }
    });
    Ok(view)
}

fn block_entity_to_view(
    st: &DaemonState,
    store: &ObjectModelStore,
    b: &BlockEntity,
) -> BlockView {
    let is_local = store.is_local(b);
    BlockView {
        block_id: b.block_id.clone(),
        label: b.label.clone(),
        creator_name: b.creator_name.clone(),
        flavor: b.flavor.clone(),
        host_id: b.host_id.clone(),
        owner: st.runtime.block_owner(&b.block_id),
        reachable: if is_local { None } else { Some(true) },
        node_id: if is_local { None } else { b.node_id.clone() },
        panel_config: b.panel_config.clone(),
    }
}

fn block_entity_to_listing(
    st: &DaemonState,
    store: &ObjectModelStore,
    b: &BlockEntity,
) -> BlockListing {
    let is_local = store.is_local(b);
    let sess = store.sessions.iter().find(|s| s.session_id == b.session_id);
    let window_id = sess
        .and_then(|s| s.window_of(&b.block_id))
        .map(|w| w.window_id.clone());
    let placement = if window_id.is_some() {
        Placement::Placed
    } else {
        Placement::Detached
    };
    BlockListing {
        block_id: b.block_id.clone(),
        label: b.label.clone(),
        creator_name: b.creator_name.clone(),
        flavor: b.flavor.clone(),
        host_id: b.host_id.clone(),
        placement,
        window_id,
        owner: st.runtime.block_owner(&b.block_id),
        reachable: if is_local { None } else { Some(true) },
        node_id: if is_local { None } else { b.node_id.clone() },
        panel_config: b.panel_config.clone(),
    }
}

// ---------------------------------------------------------------------------
// Read-only / Runtime-only / Hosts / Server dispatch (under `read_locked`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_readonly_or_runtime(
    st: &DaemonState,
    store: &ObjectModelStore,
    foreign_count: u64,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
    kill_after: &mut Vec<BlockId>,
) -> Result<Value, RpcError> {
    let name = spec.name;
    match name {
        "server.status" => {
            let _: Empty = parse_payload(payload)?;
            to_json(build_server_status(st, store, foreign_count, auth.caller == CallerKind::Share))
        }
        "server.version" => {
            let _: Empty = parse_payload(payload)?;
            to_json(ServerVersion {
                rex_version: APP_VERSION.to_string(),
                platform: platform_string(),
                dirty: BUILD_DIRTY,
                commit: (!BUILD_COMMIT.is_empty() && BUILD_COMMIT != "unknown")
                    .then(|| BUILD_COMMIT.to_string()),
                built_at: (!BUILD_TIME.is_empty() && BUILD_TIME != "unknown")
                    .then(|| BUILD_TIME.to_string()),
                api_revision: Some(KORE_API_REVISION),
                api_min_revision: Some(KORE_API_MIN_REVISION),
            })
        }
        "server.whoami" => {
            let _: Empty = parse_payload(payload)?;
            to_json(ServerWhoami {
                principal: auth.principal.clone(),
                account: None,
            })
        }
        "server.config_reload" => {
            let _: Empty = parse_payload(payload)?;
            let gen = st.runtime.bump_config_generation();
            let (mut diagnostics, km_hash, _km_changed) = st.keymap.reload_from_disk();
            let (host_diags, hosts_hash, hosts_changed) = st.hosts_store.reload_from_disk();
            diagnostics.extend(host_diags);
            let effective_hash = if !km_hash.is_empty() {
                km_hash
            } else {
                hosts_hash.clone()
            };
            let mut events = vec![Event::KeymapChanged(KeymapChangedPayload {
                generation: gen,
                hash: effective_hash,
            })];
            if hosts_changed {
                events.push(Event::HostsChanged(HostsChangedPayload { hash: hosts_hash }));
            }
            st.event_bus.publish_batch(events);
            to_json(ConfigReloadResponse {
                generation: gen,
                diagnostics,
            })
        }
        "server.pairing.open" => {
            let name_override = match payload {
                None | Some(Value::Null) => None,
                Some(Value::Object(m)) => m
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "server.pairing.open expects an object",
                    ));
                }
            };
            let label = name_override.unwrap_or_else(|| st.label.clone());
            let mut addrs = default_daemon_addrs(st);
            if addrs.is_empty() {
                let sock = st
                    .model_store
                    .path()
                    .parent()
                    .map(|p| format!("unix://{}", p.join("daemon.sock").display()))
                    .unwrap_or_else(|| "unix://daemon.sock".into());
                addrs.push(sock);
            }
            let transport = Some(if st.tls_enabled {
                kore_proto::endpoint::TransportKind::Https
            } else {
                kore_proto::endpoint::TransportKind::Http
            });
            let (pairing, link) = st.pairing.rpc_open(
                &st.host_id,
                &label,
                addrs,
                st.tls_fingerprint.clone(),
                transport,
            );
            Ok(json!({ "pairing": pairing, "link": link }))
        }
        "server.pairing.confirm" => {
            let device_id = payload
                .and_then(|v| v.get("device_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::BadRequest,
                        "server.pairing.confirm requires device_id",
                    )
                })?;
            match st.pairing.rpc_confirm(device_id) {
                Ok((pairing, _token)) => Ok(json!({ "pairing": pairing })),
                Err(_) => Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no pending pairing request for {device_id:?}"),
                )),
            }
        }
        "server.pairing.reject" => {
            let device_id = payload
                .and_then(|v| v.get("device_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::BadRequest,
                        "server.pairing.reject requires device_id",
                    )
                })?;
            match st.pairing.rpc_reject(device_id) {
                Ok(pairing) => Ok(json!({ "pairing": pairing })),
                Err(_) => Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no pending pairing request for {device_id:?}"),
                )),
            }
        }
        "server.pairing.close" => {
            let _: Empty = parse_payload(payload)?;
            let pairing = st.pairing.rpc_close();
            Ok(json!({ "pairing": pairing }))
        }
        "server.pairing.remove" => {
            let device_id = payload
                .and_then(|v| v.get("device_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::BadRequest,
                        "server.pairing.remove requires device_id",
                    )
                })?;
            match st.pairing.rpc_remove(device_id) {
                Ok(pairing) => Ok(json!({ "pairing": pairing })),
                Err(_) => Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no paired device {device_id:?}"),
                )),
            }
        }
        "server.stop" => {
            let req: ServerStopRequest = parse_payload(payload)?;
            if req.if_idle.unwrap_or(false)
                && (!store.sessions.is_empty() || !store.blocks.is_empty())
            {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "server is busy; cannot stop with if_idle=true",
                ));
            }
            st.shutdown_notify.notify_one();
            Ok(json!({}))
        }
        "hosts.list" => {
            let _: Empty = parse_payload(payload)?;
            let mut resp = st.hosts_store.list()?;
            if !Access::Owner.allows(auth.caller) {
                for h in &mut resp.hosts {
                    h.extra.remove("token");
                }
            }
            to_json(resp)
        }
        "hosts.put" => {
            let req: HostsPutRequest = parse_payload(payload)?;
            let (resp, changed) = st.hosts_store.put(req.host)?;
            if changed {
                st.event_bus.publish(
                    Event::HostsChanged(HostsChangedPayload {
                        hash: resp.hash.clone(),
                    }),
                    None,
                    None,
                );
            }
            to_json(resp)
        }
        "hosts.remove" => {
            let req: HostsRemoveRequest = parse_payload(payload)?;
            let (resp, changed) = st.hosts_store.remove(req.id.as_ref())?;
            if changed {
                st.event_bus.publish(
                    Event::HostsChanged(HostsChangedPayload {
                        hash: resp.hash.clone(),
                    }),
                    None,
                    None,
                );
            }
            to_json(resp)
        }
        "help.all" => {
            let _: Empty = parse_payload(payload)?;
            Ok(build_help_all())
        }
        "block_creator.list" => {
            let _: Empty = parse_payload(payload)?;
            to_json(BlockCreatorListResponse {
                creators: all_block_creators(st.identity.host_id.clone()),
            })
        }

        // Sessions & Attachment
        "session.list" => {
            let _: Empty = parse_payload(payload)?;
            let sessions: Vec<SessionSummary> = store
                .sessions
                .iter()
                .filter(|s| {
                    auth.share_scope
                        .as_ref()
                        .is_none_or(|sh| sh.session_id == s.session_id)
                })
                .map(|s| SessionSummary {
                    session_id: s.session_id.clone(),
                    label: s.label.clone(),
                })
                .collect();
            to_json(SessionListResponse { sessions })
        }
        "session.view" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            to_json(build_session_view(st, store, &req.session_id, auth.share_scope.as_ref())?)
        }
        "session.list_blocks" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let mut blocks: Vec<BlockListing> = store
                .blocks
                .iter()
                .filter(|b| b.session_id == req.session_id)
                .filter(|b| {
                    auth.share_scope
                        .as_ref()
                        .is_none_or(|sh| sh.block_id == b.block_id)
                })
                .map(|b| block_entity_to_listing(st, store, b))
                .collect();
            blocks.sort_by(|a, b| a.block_id.cmp(&b.block_id));
            to_json(ListBlocksResponse { blocks })
        }
        "session.describe_block" => {
            let req: BlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let Some(b) = store
                .block(&req.block_id)
                .filter(|b| b.session_id == req.session_id)
            else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no block {} in session {}", req.block_id, req.session_id),
                ));
            };
            let api = if is_terminal_creator(&b.creator_name) {
                Some(terminal_block_api())
            } else if b.creator_name == TUNNEL_CREATOR {
                Some(tunnel_block_creator(st.identity.host_id.clone()).api)
            } else if b.creator_name == FILE_CREATOR {
                Some(file_block_creator(st.identity.host_id.clone()).api)
            } else if b.creator_name == BROWSER_CREATOR {
                Some(browser_block_creator(st.identity.host_id.clone()).api)
            } else {
                None
            };
            let command_history = st
                .pty
                .command_history(b.block_id.as_str())
                .filter(|h| {
                    h.last_prompt_at.is_some()
                        || h.last_command.is_some()
                        || h.running_command.is_some()
                        || !h.history.is_empty()
                })
                .and_then(|h| serde_json::to_value(h).ok());
            to_json(DescribeBlockResponse {
                block: block_entity_to_listing(st, store, b),
                api,
                command_history,
            })
        }
        "session.list_clients" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let clients = st.event_bus.list_session_clients(&req.session_id);
            to_json(ListClientsResponse { clients })
        }
        "session.help" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let mut doc = build_help_all();
            if let Value::Object(ref mut map) = doc {
                map.insert(
                    "http".into(),
                    json!({ "base": "/api/v2/call", "session_id": req.session_id }),
                );
            }
            Ok(doc)
        }
        "session.attach" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            st.event_bus.join_session(client_id, &req.session_id);
            let view = build_session_view(st, store, &req.session_id, auth.share_scope.as_ref())?;
            to_json(SessionAttachResponse {
                client_id: client_id.clone(),
                view,
            })
        }
        "session.attach_all" => {
            let req: AttachAllRequest = parse_payload(payload)?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            st.event_bus.set_event_scope(client_id, req.event_scope);
            let sessions: Vec<SessionSummary> = store
                .sessions
                .iter()
                .map(|s| SessionSummary {
                    session_id: s.session_id.clone(),
                    label: s.label.clone(),
                })
                .collect();
            to_json(SessionListResponse { sessions })
        }
        "session.bootstrap" => {
            let req: BootstrapRequest = parse_payload(payload)?;
            if req.data_tickets.len() > BOOTSTRAP_DATA_TICKET_KINDS_MAX {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!(
                        "at most {BOOTSTRAP_DATA_TICKET_KINDS_MAX} data_tickets entries allowed"
                    ),
                ));
            }
            if let Some(ref share) = auth.share_scope {
                req.check_share(&share.session_id)?;
            }
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            st.event_bus.set_event_scope(client_id, req.event_scope);
            let visible_sessions: Vec<SessionSummary> = store
                .sessions
                .iter()
                .filter(|s| {
                    auth.share_scope
                        .as_ref()
                        .is_none_or(|sh| sh.session_id == s.session_id)
                })
                .map(|s| SessionSummary {
                    session_id: s.session_id.clone(),
                    label: s.label.clone(),
                })
                .collect();

            let (selected_session, attached_sessions) = match &req.attach_session_ids {
                Some(explicit_ids) => {
                    let mut attached = Vec::new();
                    for sid in explicit_ids {
                        if let Some(sess) = store.sessions.iter().find(|s| &s.session_id == sid) {
                            st.event_bus.join_session(client_id, sid);
                            let view = build_session_view(st, store, sid, auth.share_scope.as_ref())?;
                            attached.push(AttachedSession {
                                session: SessionSummary {
                                    session_id: sess.session_id.clone(),
                                    label: sess.label.clone(),
                                },
                                view,
                            });
                        }
                    }
                    (None, Some(attached))
                }
                None => {
                    let pick = req
                        .preferred_session_id
                        .as_ref()
                        .and_then(|pid| visible_sessions.iter().find(|s| &s.session_id == pid))
                        .or_else(|| visible_sessions.first())
                        .cloned();
                    let sel = if let Some(summary) = pick {
                        st.event_bus.join_session(client_id, &summary.session_id);
                        let view = build_session_view(st, store, &summary.session_id, auth.share_scope.as_ref())?;
                        Some(AttachedSession {
                            session: summary,
                            view,
                        })
                    } else {
                        None
                    };
                    (sel, None)
                }
            };

            // Mint requested one-time data tickets for matching blocks in attached sessions.
            let mut data_tickets = Vec::new();
            if !req.data_tickets.is_empty() {
                let mut attached_sids: Vec<SessionId> = Vec::new();
                if let Some(ref sel) = selected_session {
                    attached_sids.push(sel.session.session_id.clone());
                }
                if let Some(ref list) = attached_sessions {
                    for a in list {
                        if !attached_sids.contains(&a.session.session_id) {
                            attached_sids.push(a.session.session_id.clone());
                        }
                    }
                }
                for dt_req in &req.data_tickets {
                    let req_creator = canonical_terminal_name(&dt_req.creator_name);
                    for blk in store.blocks.iter().filter(|b| {
                        attached_sids.contains(&b.session_id)
                            && is_terminal_block(&b.creator_name, &b.flavor)
                            && (b.creator_name == req_creator.as_ref()
                                || b.creator_name == dt_req.creator_name)
                            && auth
                                .share_scope
                                .as_ref()
                                .is_none_or(|sh| sh.block_id == b.block_id)
                    }) {
                        let subproto = dt_req
                            .subprotocol
                            .clone()
                            .or_else(|| Some(DATA_SUBPROTOCOL_BYTES_V1.to_string()));
                        let (ticket, expires_in_ms) = st.data_tickets.mint(
                            DataTicketKind::BlockBytes {
                                session_id: blk.session_id.clone(),
                                block_id: blk.block_id.clone(),
                                data_ref_id: dt_req.data_ref_id.clone(),
                                access: auth.data_access(),
                            },
                            subproto.clone(),
                        );
                        data_tickets.push(DataTicket {
                            session_id: blk.session_id.clone(),
                            block_id: blk.block_id.clone(),
                            data_ref_id: dt_req.data_ref_id.clone(),
                            ticket,
                            expires_in_ms,
                            subprotocol: subproto,
                        });
                    }
                }
            }

            to_json(BootstrapResponse {
                client_id: client_id.clone(),
                server_status: build_server_status(st, store, foreign_count, auth.caller == CallerKind::Share),
                attach_all: SessionListResponse {
                    sessions: visible_sessions,
                },
                selected_session,
                attached_sessions,
                data_tickets,
            })
        }
        "session.detach" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            if st.event_bus.leave_session(client_id, &req.session_id) {
                // Pass owned blocks in this session on and free caller's undo holds there.
                let sess_blocks: Vec<BlockId> = store
                    .blocks
                    .iter()
                    .filter(|b| b.session_id == req.session_id)
                    .map(|b| b.block_id.clone())
                    .collect();
                let (_, owner_events) = st.runtime.disown_blocks(
                    &req.session_id,
                    client_id,
                    &sess_blocks,
                    "disconnect",
                    |c| st.event_bus.is_client_connected(c),
                );
                for bid in &sess_blocks {
                    st.event_bus.remove_owned_block(client_id, bid);
                }
                let (hold_kills, hold_events) = st
                    .runtime
                    .release_client_session_holds(client_id, &req.session_id);
                kill_after.extend(hold_kills);
                let mut all = owner_events;
                all.extend(hold_events);
                if !all.is_empty() {
                    st.event_bus.publish_batch(all);
                }
            }
            Ok(json!({}))
        }

        // Ownership
        "session.own_block" => {
            let req: OwnBlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            let target_ids: Vec<BlockId> = if req.block_ids.is_empty() {
                store
                    .blocks
                    .iter()
                    .filter(|b| b.session_id == req.session_id)
                    .map(|b| b.block_id.clone())
                    .collect()
            } else {
                for bid in &req.block_ids {
                    if !store
                        .block(bid)
                        .is_some_and(|b| b.session_id == req.session_id)
                    {
                        return Err(RpcError::new(
                            ErrorCode::BadRequest,
                            format!("unknown block {bid} in session {}", req.session_id),
                        ));
                    }
                }
                req.block_ids
            };
            let mode = req.mode.unwrap_or(OwnMode::Take);
            let reason = match mode {
                OwnMode::Take => "take",
                OwnMode::Request => "request",
            };
            let (blocks, events) =
                st.runtime
                    .own_blocks(&req.session_id, client_id, &target_ids, mode, reason);
            for b in &blocks {
                if b.owner.as_ref() == Some(client_id) {
                    st.event_bus.record_owned_block(client_id, b.block_id.clone());
                }
            }
            if !events.is_empty() {
                st.event_bus.publish_batch(events);
            }
            to_json(BlockOwnersResponse { blocks })
        }
        "session.disown_block" => {
            let req: DisownBlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            let target_ids: Vec<BlockId> = if req.block_ids.is_empty() {
                store
                    .blocks
                    .iter()
                    .filter(|b| b.session_id == req.session_id)
                    .map(|b| b.block_id.clone())
                    .collect()
            } else {
                for bid in &req.block_ids {
                    if !store
                        .block(bid)
                        .is_some_and(|b| b.session_id == req.session_id)
                    {
                        return Err(RpcError::new(
                            ErrorCode::BadRequest,
                            format!("unknown block {bid} in session {}", req.session_id),
                        ));
                    }
                }
                req.block_ids
            };
            let (blocks, events) = st.runtime.disown_blocks(
                &req.session_id,
                client_id,
                &target_ids,
                "disown",
                |c| st.event_bus.is_client_connected(c),
            );
            for bid in &target_ids {
                st.event_bus.remove_owned_block(client_id, bid);
            }
            if !events.is_empty() {
                st.event_bus.publish_batch(events);
            }
            to_json(BlockOwnersResponse { blocks })
        }

        // Clients & Reply
        "client.list" => {
            let req: ClientListRequest = parse_payload(payload)?;
            let clients = st
                .event_bus
                .list_clients(&req.kinds, req.session_id.as_ref());
            to_json(ListClientsResponse { clients })
        }
        "client.inspect" => {
            let req: ClientInspectRequest = parse_payload(payload)?;
            let Some(client) = st.event_bus.inspect_client(&req.client_id) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no client {}", req.client_id),
                ));
            };
            to_json(ClientInspectResponse {
                client,
                actions: st.keymap.get_client_actions(&req.client_id),
            })
        }
        "client.set_label" => {
            let req: ClientSetLabelRequest = parse_payload(payload)?;
            if req.label.len() > CLIENT_LABEL_MAX_BYTES || req.label.chars().any(char::is_control) {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!(
                        "client label must be <= {CLIENT_LABEL_MAX_BYTES} bytes with no control characters"
                    ),
                ));
            }
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            st.event_bus.set_client_label(client_id, req.label);
            Ok(json!({}))
        }
        "client.reply" => {
            let req: ClientReplyRequest = parse_payload(payload)?;
            if req.result.is_some() == req.error.is_some() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "client.reply requires exactly one of result or error",
                ));
            }
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            let outcome = if let Some(err) = req.error {
                Err(RpcError::new(parse_reply_error_code(&err.code), err.message))
            } else {
                Ok(req.result)
            };
            st.runtime
                .complete_perform(&req.call_id, client_id, outcome)?;
            Ok(json!({}))
        }
        "client.keymap" => {
            let obj = match payload {
                None | Some(Value::Null) => serde_json::Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "client.keymap requires JSON object payload",
                    ));
                }
            };
            let declared_actions: Option<Vec<ClientActionInfo>> = match obj.get("actions") {
                None | Some(Value::Null) => None,
                Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| {
                    RpcError::new(ErrorCode::BadRequest, format!("invalid actions: {e}"))
                })?),
            };
            let server_actions_mode = obj
                .get("server_actions")
                .and_then(Value::as_str)
                .unwrap_or("all");
            let defaults: Vec<KeyLayer> = match obj.get("defaults") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                    RpcError::new(ErrorCode::BadRequest, format!("invalid defaults: {e}"))
                })?,
            };
            let overrides: Vec<KeyLayer> = match obj.get("overrides") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                    RpcError::new(ErrorCode::BadRequest, format!("invalid overrides: {e}"))
                })?,
            };
            Ok(st.keymap.resolve_keymap(
                origin.ws_client_id(),
                declared_actions,
                server_actions_mode,
                defaults,
                overrides,
                server_block_action_infos(),
            ))
        }
        "client.set_script" => {
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            let Some(obj) = payload.and_then(Value::as_object) else {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "client.set_script requires JSON object with scripts",
                ));
            };
            let scripts_val = obj.get("scripts").ok_or_else(|| {
                RpcError::new(
                    ErrorCode::BadRequest,
                    "client.set_script requires scripts field",
                )
            })?;
            let scripts: Vec<(String, String)> = match scripts_val {
                Value::Null => Vec::new(),
                Value::Array(arr) => {
                    let mut list = Vec::with_capacity(arr.len());
                    for item in arr {
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let source = item
                            .get("source")
                            .or_else(|| item.get("code"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        list.push((name, source));
                    }
                    list
                }
                _ => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "scripts must be an array or null",
                    ));
                }
            };
            let (bindings, diagnostics) = st.keymap.set_client_scripts(client_id, scripts);
            Ok(json!({
                "bindings": bindings,
                "all_keys": false,
                "diagnostics": diagnostics,
            }))
        }

        // Target Resolution & Completion
        "target.resolve" => {
            let req: TargetResolveRequest = parse_payload(payload)?;
            let clients = st.event_bus.list_clients(&[], None);
            to_json(resolve_targets(store, &clients, &req)?)
        }
        "target.complete" => {
            let req: TargetCompleteRequest = parse_payload(payload)?;
            let clients = st.event_bus.list_clients(&[], None);
            to_json(complete_targets(store, &clients, &req)?)
        }

        // Data stream ticket minting (`data.connect` -> `/ws/data?ticket=...`)
        "data.connect" => {
            let req: DataConnectRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), Some(&req.block_id))?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            if req.data_ref_id.trim().is_empty() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "data_ref_id must not be empty",
                ));
            }
            let Some(blk) = store
                .block(&req.block_id)
                .filter(|b| b.session_id == req.session_id)
            else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no block {} in session {}", req.block_id, req.session_id),
                ));
            };
            let subproto = req
                .subprotocol
                .or_else(|| Some(DATA_SUBPROTOCOL_BYTES_V1.to_string()));
            let kind = if blk.creator_name == TUNNEL_CREATOR {
                if auth.caller == CallerKind::Share {
                    return Err(RpcError::new(
                        ErrorCode::Refused,
                        "share links may not connect to tunnel data streams",
                    ));
                }
                if blk.flavor == TUNNEL_LISTEN_FLAVOR || req.data_ref_id == "tunnel:accept" {
                    if !st.data_tickets.has_tunnel_listener(blk.block_id.as_str()) {
                        return Err(RpcError::new(
                            ErrorCode::NotFound,
                            format!("tunnel listener for block {} is not active", req.block_id),
                        ));
                    }
                    DataTicketKind::TunnelAccept {
                        session_id: req.session_id,
                        block_id: req.block_id,
                    }
                } else {
                    let opts = blk.options.as_ref();
                    if let Some(unix_path) = opts
                        .and_then(|o| o.get("connect_unix"))
                        .and_then(Value::as_str)
                    {
                        if !Access::Owner.allows(auth.caller) {
                            return Err(RpcError::new(
                                ErrorCode::Refused,
                                "unix socket tunnel dial requires owner access",
                            ));
                        }
                        let resolved = crate::data_stream::expand_server_socket_path(unix_path)
                            .map_err(|e| RpcError::new(ErrorCode::BadRequest, e))?;
                        crate::data_stream::validate_tunnel_unix_path(&st.runtime_dir, &resolved)
                            .map_err(|e| RpcError::new(ErrorCode::Refused, e))?;
                        DataTicketKind::TunnelDialUnix {
                            session_id: req.session_id,
                            block_id: req.block_id,
                            socket_path: resolved,
                        }
                    } else if let (Some(host), Some(port)) = (
                        opts.and_then(|o| o.get("connect_host")).and_then(Value::as_str),
                        opts.and_then(|o| o.get("connect_port")).and_then(Value::as_u64),
                    ) {
                        DataTicketKind::TunnelStream {
                            session_id: req.session_id,
                            block_id: req.block_id,
                            target_host: host.to_string(),
                            target_port: port as u16,
                        }
                    } else if let Some(rest) = req.data_ref_id.strip_prefix("tunnel:dial:unix:") {
                        if !Access::Owner.allows(auth.caller) {
                            return Err(RpcError::new(
                                ErrorCode::Refused,
                                "unix socket tunnel dial requires owner access",
                            ));
                        }
                        let resolved = crate::data_stream::expand_server_socket_path(rest)
                            .map_err(|e| RpcError::new(ErrorCode::BadRequest, e))?;
                        crate::data_stream::validate_tunnel_unix_path(&st.runtime_dir, &resolved)
                            .map_err(|e| RpcError::new(ErrorCode::Refused, e))?;
                        DataTicketKind::TunnelDialUnix {
                            session_id: req.session_id,
                            block_id: req.block_id,
                            socket_path: resolved,
                        }
                    } else if let Some(rest) = req.data_ref_id.strip_prefix("tunnel:dial:tcp:") {
                        let (h, p_str) = rest.rsplit_once(':').ok_or_else(|| {
                            RpcError::new(ErrorCode::BadRequest, "invalid tunnel tcp target")
                        })?;
                        let port: u16 = p_str.parse().map_err(|_| {
                            RpcError::new(ErrorCode::BadRequest, "invalid tunnel tcp port")
                        })?;
                        DataTicketKind::TunnelStream {
                            session_id: req.session_id,
                            block_id: req.block_id,
                            target_host: h.to_string(),
                            target_port: port,
                        }
                    } else {
                        return Err(RpcError::new(
                            ErrorCode::BadRequest,
                            "tunnel dial block missing connect target",
                        ));
                    }
                }
            } else if !is_terminal_block(&blk.creator_name, &blk.flavor) {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!(
                        "block {} (flavor {:?}) does not support data streams",
                        req.block_id, blk.flavor
                    ),
                ));
            } else {
                DataTicketKind::BlockBytes {
                    session_id: req.session_id,
                    block_id: req.block_id,
                    data_ref_id: req.data_ref_id,
                    access: auth.data_access(),
                }
            };
            let (ticket, expires_in_ms) = st.data_tickets.mint(kind, subproto);
            to_json(DataConnectResponse {
                ticket,
                expires_in_ms,
            })
        }
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unhandled method {other:?}"),
        )),
    }
}
