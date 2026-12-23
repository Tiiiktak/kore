//! Target resolution and completion (`target.resolve` & `target.complete`)
//! strictly following `PROTOCOL_V2.md` §Target resolution.

use std::collections::BTreeSet;

use kore_proto::object_model::{
    id_matches_suffix, is_id_suffix_query, short_id, BlockEntity, ClientInfo, ClientKind,
    Completion, CompletionForm, ConnectionState, ErrorCode, ObjectModelStore, ResolveResult,
    ResolveStatus, RpcError, SessionEntity, TargetCompleteRequest, TargetCompleteResponse,
    TargetContext, TargetKind, TargetRef, TargetResolveRequest, TargetResolveResponse, TargetScope,
    WindowEntity, PRINCIPAL_KIND_SHARE,
};

fn has_control_char(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn validate_kinds_and_scope(
    kinds: &[TargetKind],
    scope: Option<&TargetScope>,
) -> Result<(), RpcError> {
    if kinds.is_empty() {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "kinds must contain at least one target kind",
        ));
    }
    let mut seen = BTreeSet::new();
    for k in kinds {
        let tag = match k {
            TargetKind::Session => 0u8,
            TargetKind::Window => 1u8,
            TargetKind::Block => 2u8,
            TargetKind::Client => 3u8,
            TargetKind::Unknown => {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "unknown target kind",
                ));
            }
        };
        if !seen.insert(tag) {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "each target kind may appear at most once in kinds",
            ));
        }
    }
    if kinds.contains(&TargetKind::Client) && kinds.len() > 1 {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "client kind may only be requested alone",
        ));
    }
    if let Some(sc) = scope {
        if let Some(ref s) = sc.session {
            if s.trim().is_empty() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "scope.session cannot be empty",
                ));
            }
            if has_control_char(s) {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "scope.session contains a control character",
                ));
            }
        }
        if let Some(ref w) = sc.window {
            if w.trim().is_empty() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "scope.window cannot be empty",
                ));
            }
            if has_control_char(w) {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "scope.window contains a control character",
                ));
            }
        }
        let has_any_scope = sc.session.is_some() || sc.window.is_some();
        if has_any_scope && kinds.contains(&TargetKind::Session) {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "scope is not allowed when kinds includes session",
            ));
        }
        if has_any_scope && kinds.contains(&TargetKind::Client) {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "scope is not allowed when kinds is client",
            ));
        }
        if sc.window.is_some() && kinds != [TargetKind::Block] {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "scope.window is only allowed when kinds is [block]",
            ));
        }
    }
    Ok(())
}

fn looks_like_full_id(q: &str) -> bool {
    q.starts_with("session:")
        || q.starts_with("window:")
        || q.starts_with("block:")
        || q.starts_with("client:")
}

fn session_ref(s: &SessionEntity) -> TargetRef {
    TargetRef {
        kind: TargetKind::Session,
        label: s.label.clone(),
        session_id: Some(s.session_id.clone()),
        window_id: None,
        block_id: None,
        client_id: None,
        ordinal: None,
        location: None,
    }
}

fn window_ref(s: &SessionEntity, w: &WindowEntity, ordinal: usize) -> TargetRef {
    TargetRef {
        kind: TargetKind::Window,
        label: w.label.clone(),
        session_id: Some(s.session_id.clone()),
        window_id: Some(w.window_id.clone()),
        block_id: None,
        client_id: None,
        ordinal: Some(ordinal as u32),
        location: Some(format!("in {}", s.label)),
    }
}

fn block_ref(s: &SessionEntity, b: &BlockEntity) -> TargetRef {
    if let Some((idx, w)) = s
        .windows
        .iter()
        .enumerate()
        .find(|(_, w)| w.block_ids().contains(&&b.block_id))
    {
        TargetRef {
            kind: TargetKind::Block,
            label: b.label.clone(),
            session_id: Some(s.session_id.clone()),
            window_id: Some(w.window_id.clone()),
            block_id: Some(b.block_id.clone()),
            client_id: None,
            ordinal: None,
            location: Some(format!("window {}", idx + 1)),
        }
    } else {
        TargetRef {
            kind: TargetKind::Block,
            label: b.label.clone(),
            session_id: Some(s.session_id.clone()),
            window_id: None,
            block_id: Some(b.block_id.clone()),
            client_id: None,
            ordinal: None,
            location: Some("detached".to_string()),
        }
    }
}

fn client_label(c: &ClientInfo) -> String {
    c.info
        .as_ref()
        .and_then(|i| i.label.clone())
        .or_else(|| c.info.as_ref().and_then(|i| i.name.clone()))
        .unwrap_or_else(|| c.client_id.0.clone())
}

fn client_ref(c: &ClientInfo) -> TargetRef {
    TargetRef {
        kind: TargetKind::Client,
        label: client_label(c),
        session_id: None,
        window_id: None,
        block_id: None,
        client_id: Some(c.client_id.clone()),
        ordinal: None,
        location: None,
    }
}

fn finalize_matches(query: &str, matches: Vec<TargetRef>, not_found_reason: &str) -> ResolveResult {
    match matches.len() {
        0 => ResolveResult {
            query: query.to_string(),
            status: ResolveStatus::NotFound,
            target: None,
            candidates: Vec::new(),
            reason: Some(not_found_reason.to_string()),
        },
        1 => ResolveResult {
            query: query.to_string(),
            status: ResolveStatus::Resolved,
            target: matches.into_iter().next(),
            candidates: Vec::new(),
            reason: None,
        },
        n => ResolveResult {
            query: query.to_string(),
            status: ResolveStatus::Ambiguous,
            target: None,
            candidates: matches,
            reason: Some(format!("{n} targets match {query:?}")),
        },
    }
}

/// Resolve the caller's default session from `context.block_id` first, then `context.session_id`.
fn context_session<'a>(
    store: &'a ObjectModelStore,
    ctx: Option<&TargetContext>,
) -> Option<&'a SessionEntity> {
    let ctx = ctx?;
    if let Some(ref bid) = ctx.block_id {
        if let Some(b) = store.block(bid) {
            if let Some(s) = store.sessions.iter().find(|s| s.session_id == b.session_id) {
                return Some(s);
            }
        }
    }
    if let Some(ref sid) = ctx.session_id {
        if let Some(s) = store.sessions.iter().find(|s| &s.session_id == sid) {
            return Some(s);
        }
    }
    None
}

enum ScopeResolution<'a> {
    Resolved {
        session: Option<&'a SessionEntity>,
        window: Option<&'a WindowEntity>,
    },
    Failed {
        status: ResolveStatus,
        candidates: Vec<TargetRef>,
        reason: String,
    },
}

fn resolve_scope<'a>(
    store: &'a ObjectModelStore,
    ctx: Option<&TargetContext>,
    scope: Option<&TargetScope>,
) -> ScopeResolution<'a> {
    let sess = if let Some(sq) = scope.and_then(|s| s.session.as_deref()) {
        let r = resolve_session_query(store, sq, ctx);
        match r.status {
            ResolveStatus::Resolved => {
                let sid = r.target.and_then(|t| t.session_id);
                sid.and_then(|id| store.sessions.iter().find(|s| s.session_id == id))
            }
            other => {
                return ScopeResolution::Failed {
                    status: other,
                    candidates: r.candidates,
                    reason: r
                        .reason
                        .unwrap_or_else(|| format!("scope.session {sq:?} did not resolve")),
                };
            }
        }
    } else {
        context_session(store, ctx).or_else(|| {
            if store.sessions.len() == 1 {
                store.sessions.first()
            } else {
                None
            }
        })
    };

    let win = if let Some(wq) = scope.and_then(|s| s.window.as_deref()) {
        let Some(s) = sess else {
            return ScopeResolution::Failed {
                status: ResolveStatus::NotFound,
                candidates: Vec::new(),
                reason: "no session in scope for scope.window".into(),
            };
        };
        let r = resolve_window_query_in_session(s, wq, ctx);
        match r.status {
            ResolveStatus::Resolved => {
                let wid = r.target.and_then(|t| t.window_id);
                wid.and_then(|id| s.windows.iter().find(|w| w.window_id == id))
            }
            other => {
                return ScopeResolution::Failed {
                    status: other,
                    candidates: r.candidates,
                    reason: r
                        .reason
                        .unwrap_or_else(|| format!("scope.window {wq:?} did not resolve")),
                };
            }
        }
    } else {
        None
    };

    ScopeResolution::Resolved {
        session: sess,
        window: win,
    }
}

fn resolve_session_query(
    store: &ObjectModelStore,
    q: &str,
    ctx: Option<&TargetContext>,
) -> ResolveResult {
    if q.is_empty() {
        if let Some(s) = context_session(store, ctx) {
            return finalize_matches(q, vec![session_ref(s)], "no session");
        }
        if store.sessions.len() == 1 {
            return finalize_matches(q, vec![session_ref(&store.sessions[0])], "no session");
        }
        return finalize_matches(q, Vec::new(), "no default session");
    }
    // Step 1: Full ID (including block: ID -> owning session)
    if looks_like_full_id(q) {
        if q.starts_with("session:") {
            let m: Vec<TargetRef> = store
                .sessions
                .iter()
                .filter(|s| s.session_id.as_str() == q)
                .map(session_ref)
                .collect();
            return finalize_matches(q, m, "session not found");
        }
        if q.starts_with("block:") {
            // Universal Invariant I2: NEVER silently escalate a `block:` ID into its
            // owning session — prevents `kore session kill block:...` from wiping all
            // windows in the session.
            return finalize_matches(
                q,
                Vec::new(),
                "block ID cannot be resolved as a session target; use 'kore block close <id>'",
            );
        }
        return finalize_matches(q, Vec::new(), "session not found");
    }
    // Step 2: Label (case-insensitive)
    let ql = q.to_lowercase();
    let by_label: Vec<TargetRef> = store
        .sessions
        .iter()
        .filter(|s| s.label.to_lowercase() == ql)
        .map(session_ref)
        .collect();
    if !by_label.is_empty() {
        return finalize_matches(q, by_label, "session not found");
    }
    // Step 4: ID suffix (4..=32 hex)
    if is_id_suffix_query(q) {
        let by_suffix: Vec<TargetRef> = store
            .sessions
            .iter()
            .filter(|s| id_matches_suffix(s.session_id.as_str(), q))
            .map(session_ref)
            .collect();
        if !by_suffix.is_empty() {
            return finalize_matches(q, by_suffix, "session not found");
        }
    }
    finalize_matches(q, Vec::new(), "session not found")
}

fn resolve_window_query_in_session(
    sess: &SessionEntity,
    q: &str,
    ctx: Option<&TargetContext>,
) -> ResolveResult {
    if q.is_empty() {
        if let Some(bid) = ctx.and_then(|c| c.block_id.as_ref()) {
            if let Some((i, w)) = sess
                .windows
                .iter()
                .enumerate()
                .find(|(_, w)| w.block_ids().contains(&bid))
            {
                return finalize_matches(q, vec![window_ref(sess, w, i + 1)], "window not found");
            }
        }
        if let Some(ref aid) = sess.active_window_id {
            if let Some((i, w)) = sess
                .windows
                .iter()
                .enumerate()
                .find(|(_, w)| &w.window_id == aid)
            {
                return finalize_matches(q, vec![window_ref(sess, w, i + 1)], "window not found");
            }
        }
        return finalize_matches(q, Vec::new(), "no active window");
    }
    if looks_like_full_id(q) {
        let m: Vec<TargetRef> = sess
            .windows
            .iter()
            .enumerate()
            .filter(|(_, w)| w.window_id.as_str() == q)
            .map(|(i, w)| window_ref(sess, w, i + 1))
            .collect();
        return finalize_matches(q, m, "window not found");
    }
    let ql = q.to_lowercase();
    let by_label: Vec<TargetRef> = sess
        .windows
        .iter()
        .enumerate()
        .filter(|(_, w)| w.label.to_lowercase() == ql)
        .map(|(i, w)| window_ref(sess, w, i + 1))
        .collect();
    if !by_label.is_empty() {
        return finalize_matches(q, by_label, "window not found");
    }
    if q.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(ord) = q.parse::<usize>() {
            if ord >= 1 {
                if let Some(w) = sess.windows.get(ord - 1) {
                    return finalize_matches(q, vec![window_ref(sess, w, ord)], "window not found");
                }
            }
        }
    }
    if is_id_suffix_query(q) {
        let by_suffix: Vec<TargetRef> = sess
            .windows
            .iter()
            .enumerate()
            .filter(|(_, w)| id_matches_suffix(w.window_id.as_str(), q))
            .map(|(i, w)| window_ref(sess, w, i + 1))
            .collect();
        if !by_suffix.is_empty() {
            return finalize_matches(q, by_suffix, "window not found");
        }
    }
    finalize_matches(q, Vec::new(), "window not found")
}

fn resolve_client_query(
    clients: &[ClientInfo],
    q: &str,
    ctx: Option<&TargetContext>,
) -> ResolveResult {
    if q.is_empty() {
        // Default client: connected app client (not lost, not share link).
        let connected_apps: Vec<&ClientInfo> = clients
            .iter()
            .filter(|c| {
                c.connection_state != Some(ConnectionState::Lost)
                    && c.principal.kind != PRINCIPAL_KIND_SHARE
                    && c.info.as_ref().and_then(|i| i.kind) == Some(ClientKind::App)
            })
            .collect();
        if let Some(cid) = ctx.and_then(|c| c.client_id.as_ref()) {
            if let Some(c) = connected_apps.iter().find(|c| &c.client_id == cid) {
                return finalize_matches(q, vec![client_ref(c)], "no app client is connected");
            }
        }
        let refs: Vec<TargetRef> = connected_apps.into_iter().map(client_ref).collect();
        return finalize_matches(q, refs, "no app client is connected");
    }
    if looks_like_full_id(q) {
        let m: Vec<TargetRef> = clients
            .iter()
            .filter(|c| c.client_id.as_str() == q)
            .map(client_ref)
            .collect();
        return finalize_matches(q, m, "client not found");
    }
    let ql = q.to_lowercase();
    let by_label: Vec<TargetRef> = clients
        .iter()
        .filter(|c| {
            c.info
                .as_ref()
                .and_then(|i| i.label.as_deref())
                .is_some_and(|l| l.to_lowercase() == ql)
        })
        .map(client_ref)
        .collect();
    if !by_label.is_empty() {
        return finalize_matches(q, by_label, "client not found");
    }
    if is_id_suffix_query(q) {
        let by_suffix: Vec<TargetRef> = clients
            .iter()
            .filter(|c| id_matches_suffix(c.client_id.as_str(), q))
            .map(client_ref)
            .collect();
        if !by_suffix.is_empty() {
            return finalize_matches(q, by_suffix, "client not found");
        }
    }
    finalize_matches(q, Vec::new(), "client not found")
}

/// Execute `target.resolve` (`PROTOCOL_V2.md` §Target resolution).
pub fn resolve_targets(
    store: &ObjectModelStore,
    clients: &[ClientInfo],
    req: &TargetResolveRequest,
) -> Result<TargetResolveResponse, RpcError> {
    validate_kinds_and_scope(&req.kinds, req.scope.as_ref())?;
    let allow_implicit_default = req.allow_implicit_default.unwrap_or(true);
    for q in &req.queries {
        if has_control_char(q) {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "target query contains a control character",
            ));
        }
        if !allow_implicit_default && q.trim().is_empty() {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "target query cannot be empty",
            ));
        }
    }

    if req.kinds == [TargetKind::Client] {
        let results = req
            .queries
            .iter()
            .map(|q| resolve_client_query(clients, q, req.context.as_ref()))
            .collect();
        return Ok(TargetResolveResponse { results });
    }

    let wants_session = req.kinds.contains(&TargetKind::Session);
    let wants_window = req.kinds.contains(&TargetKind::Window);
    let wants_block = req.kinds.contains(&TargetKind::Block);

    let scope_res = if wants_window || wants_block {
        Some(resolve_scope(store, req.context.as_ref(), req.scope.as_ref()))
    } else {
        None
    };

    let mut results = Vec::with_capacity(req.queries.len());
    for q in &req.queries {
        // If only Session is requested, use the dedicated session resolver.
        if wants_session && !wants_window && !wants_block {
            results.push(resolve_session_query(store, q, req.context.as_ref()));
            continue;
        }

        // Handle scope resolution failure for window/block-only queries.
        let (scoped_sess, scoped_win) = match scope_res.as_ref() {
            Some(ScopeResolution::Resolved { session, window }) => (*session, *window),
            Some(ScopeResolution::Failed {
                status,
                candidates,
                reason,
            }) => {
                if !wants_session {
                    results.push(ResolveResult {
                        query: q.clone(),
                        status: *status,
                        target: None,
                        candidates: candidates.clone(),
                        reason: Some(reason.clone()),
                    });
                    continue;
                }
                (None, None)
            }
            None => (None, None),
        };

        let blocks_in_scope = |sess: &SessionEntity| -> Vec<&BlockEntity> {
            if let Some(win) = scoped_win {
                let ids: BTreeSet<&kore_proto::object_model::BlockId> =
                    win.block_ids().into_iter().collect();
                store
                    .blocks
                    .iter()
                    .filter(|b| b.session_id == sess.session_id && ids.contains(&b.block_id))
                    .collect()
            } else {
                store
                    .blocks
                    .iter()
                    .filter(|b| b.session_id == sess.session_id)
                    .collect()
            }
        };

        // Empty query default
        if q.is_empty() {
            let mut m = Vec::new();
            if wants_block {
                if let Some(sess) = scoped_sess {
                    let allowed = blocks_in_scope(sess);
                    if let Some(ctx_bid) = req.context.as_ref().and_then(|c| c.block_id.as_ref()) {
                        if let Some(b) = allowed.iter().find(|b| &b.block_id == ctx_bid) {
                            m.push(block_ref(sess, b));
                        }
                    }
                    if m.is_empty() {
                        let win = scoped_win.or_else(|| {
                            sess.active_window_id
                                .as_ref()
                                .and_then(|aid| sess.windows.iter().find(|w| &w.window_id == aid))
                        });
                        if let Some(fid) = win.and_then(|w| w.focused_block_id.as_ref()) {
                            if let Some(b) = allowed.iter().find(|b| &b.block_id == fid) {
                                m.push(block_ref(sess, b));
                            }
                        }
                    }
                }
            } else if wants_window {
                if let Some(sess) = scoped_sess {
                    results.push(resolve_window_query_in_session(
                        sess,
                        q,
                        req.context.as_ref(),
                    ));
                    continue;
                }
            }
            results.push(finalize_matches(q, m, "no default target"));
            continue;
        }

        // Step 1: Full ID (if query starts like an ID, ONLY try Step 1)
        if looks_like_full_id(q) {
            let mut m = Vec::new();
            if wants_session && q.starts_with("session:") {
                for s in &store.sessions {
                    if s.session_id.as_str() == q {
                        m.push(session_ref(s));
                    }
                }
            }
            if wants_session && !wants_block && q.starts_with("block:") {
                results.push(finalize_matches(
                    q,
                    Vec::new(),
                    "block ID cannot be resolved as a session target; use 'kore block close <id>'",
                ));
                continue;
            }
            if wants_window && q.starts_with("window:") {
                if let Some(s) = scoped_sess {
                    for (i, w) in s.windows.iter().enumerate() {
                        if w.window_id.as_str() == q {
                            m.push(window_ref(s, w, i + 1));
                        }
                    }
                }
                if m.is_empty() && req.scope.is_none() {
                    for s in &store.sessions {
                        for (i, w) in s.windows.iter().enumerate() {
                            if w.window_id.as_str() == q {
                                m.push(window_ref(s, w, i + 1));
                            }
                        }
                    }
                }
            }
            if wants_block && q.starts_with("block:") {
                if let Some(s) = scoped_sess {
                    for b in blocks_in_scope(s) {
                        if b.block_id.as_str() == q {
                            m.push(block_ref(s, b));
                        }
                    }
                }
                if m.is_empty() && req.scope.is_none() {
                    for b in &store.blocks {
                        if b.block_id.as_str() == q {
                            if let Some(s) = store.sessions.iter().find(|s| s.session_id == b.session_id) {
                                m.push(block_ref(s, b));
                            }
                        }
                    }
                }
            }
            results.push(finalize_matches(q, m, "target not found"));
            continue;
        }

        // Step 2: Label (case-insensitive)
        let ql = q.to_lowercase();
        let mut by_label = Vec::new();
        if wants_session {
            for s in &store.sessions {
                if s.label.to_lowercase() == ql {
                    by_label.push(session_ref(s));
                }
            }
        }
        if wants_window {
            if let Some(s) = scoped_sess {
                for (i, w) in s.windows.iter().enumerate() {
                    if w.label.to_lowercase() == ql {
                        by_label.push(window_ref(s, w, i + 1));
                    }
                }
            }
        }
        if wants_block {
            if let Some(s) = scoped_sess {
                for b in blocks_in_scope(s) {
                    if b.label.to_lowercase() == ql {
                        by_label.push(block_ref(s, b));
                    }
                }
            }
        }
        if !by_label.is_empty() {
            results.push(finalize_matches(q, by_label, "target not found"));
            continue;
        }

        // Step 3: Window position (1-based in tab order)
        if wants_window && q.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(ord) = q.parse::<usize>() {
                if ord >= 1 {
                    if let Some(s) = scoped_sess {
                        if let Some(w) = s.windows.get(ord - 1) {
                            results.push(finalize_matches(
                                q,
                                vec![window_ref(s, w, ord)],
                                "target not found",
                            ));
                            continue;
                        }
                    }
                }
            }
        }

        // Step 4: ID suffix (4..=32 hex digits)
        if is_id_suffix_query(q) {
            let mut by_suffix = Vec::new();
            if wants_session {
                for s in &store.sessions {
                    if id_matches_suffix(s.session_id.as_str(), q) {
                        by_suffix.push(session_ref(s));
                    }
                }
            }
            if wants_window {
                if let Some(s) = scoped_sess {
                    for (i, w) in s.windows.iter().enumerate() {
                        if id_matches_suffix(w.window_id.as_str(), q) {
                            by_suffix.push(window_ref(s, w, i + 1));
                        }
                    }
                }
            }
            if wants_block {
                if let Some(s) = scoped_sess {
                    for b in blocks_in_scope(s) {
                        if id_matches_suffix(b.block_id.as_str(), q) {
                            by_suffix.push(block_ref(s, b));
                        }
                    }
                }
            }
            if !by_suffix.is_empty() {
                results.push(finalize_matches(q, by_suffix, "target not found"));
                continue;
            }
        }

        results.push(finalize_matches(q, Vec::new(), "target not found"));
    }

    Ok(TargetResolveResponse { results })
}

/// Execute `target.complete` (`PROTOCOL_V2.md` §Target resolution).
/// Lists labels (sorted ignoring case), window positions, and short IDs starting with `prefix`,
/// grouped by kind in `req.kinds` order.
pub fn complete_targets(
    store: &ObjectModelStore,
    clients: &[ClientInfo],
    req: &TargetCompleteRequest,
) -> Result<TargetCompleteResponse, RpcError> {
    validate_kinds_and_scope(&req.kinds, req.scope.as_ref())?;
    if has_control_char(&req.prefix) {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "completion prefix contains a control character",
        ));
    }
    let pfx_lower = req.prefix.to_lowercase();
    let mut completions = Vec::new();

    if req.kinds == [TargetKind::Client] {
        let mut labels: Vec<(String, TargetRef)> = Vec::new();
        let mut ids: Vec<(String, TargetRef)> = Vec::new();
        for c in clients {
            let tref = client_ref(c);
            if let Some(lbl) = c.info.as_ref().and_then(|i| i.label.as_deref()) {
                if !lbl.is_empty() && lbl.to_lowercase().starts_with(&pfx_lower) {
                    labels.push((lbl.to_string(), tref.clone()));
                }
            }
            let sid = short_id(c.client_id.as_str());
            if sid.to_lowercase().starts_with(&pfx_lower) {
                ids.push((sid, tref));
            }
        }
        labels.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        for (value, target) in labels {
            completions.push(Completion {
                value,
                form: CompletionForm::Label,
                target,
            });
        }
        for (value, target) in ids {
            completions.push(Completion {
                value,
                form: CompletionForm::Id,
                target,
            });
        }
        return Ok(TargetCompleteResponse { completions });
    }

    let (scoped_sess, scoped_win) = match resolve_scope(store, req.context.as_ref(), req.scope.as_ref()) {
        ScopeResolution::Resolved { session, window } => (session, window),
        ScopeResolution::Failed { .. } => (None, None),
    };

    for &kind in &req.kinds {
        match kind {
            TargetKind::Session => {
                let mut labels: Vec<(String, TargetRef)> = Vec::new();
                let mut ids: Vec<(String, TargetRef)> = Vec::new();
                for s in &store.sessions {
                    let tref = session_ref(s);
                    if s.label.to_lowercase().starts_with(&pfx_lower) {
                        labels.push((s.label.clone(), tref.clone()));
                    }
                    let sid = short_id(s.session_id.as_str());
                    if sid.to_lowercase().starts_with(&pfx_lower) {
                        ids.push((sid, tref));
                    }
                }
                labels.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
                for (value, target) in labels {
                    completions.push(Completion {
                        value,
                        form: CompletionForm::Label,
                        target,
                    });
                }
                for (value, target) in ids {
                    completions.push(Completion {
                        value,
                        form: CompletionForm::Id,
                        target,
                    });
                }
            }
            TargetKind::Window => {
                let Some(s) = scoped_sess else { continue };
                let mut labels: Vec<(String, TargetRef)> = Vec::new();
                let mut ordinals: Vec<(String, TargetRef)> = Vec::new();
                let mut ids: Vec<(String, TargetRef)> = Vec::new();
                for (i, w) in s.windows.iter().enumerate() {
                    let ord = i + 1;
                    let tref = window_ref(s, w, ord);
                    if w.label.to_lowercase().starts_with(&pfx_lower) {
                        labels.push((w.label.clone(), tref.clone()));
                    }
                    let ord_str = ord.to_string();
                    if ord_str.starts_with(&req.prefix) {
                        ordinals.push((ord_str, tref.clone()));
                    }
                    let sid = short_id(w.window_id.as_str());
                    if sid.to_lowercase().starts_with(&pfx_lower) {
                        ids.push((sid, tref));
                    }
                }
                labels.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
                for (value, target) in labels {
                    completions.push(Completion {
                        value,
                        form: CompletionForm::Label,
                        target,
                    });
                }
                for (value, target) in ordinals {
                    completions.push(Completion {
                        value,
                        form: CompletionForm::Ordinal,
                        target,
                    });
                }
                for (value, target) in ids {
                    completions.push(Completion {
                        value,
                        form: CompletionForm::Id,
                        target,
                    });
                }
            }
            TargetKind::Block => {
                let Some(s) = scoped_sess else { continue };
                let blocks: Vec<&BlockEntity> = if let Some(win) = scoped_win {
                    let ids: BTreeSet<&kore_proto::object_model::BlockId> =
                        win.block_ids().into_iter().collect();
                    store
                        .blocks
                        .iter()
                        .filter(|b| b.session_id == s.session_id && ids.contains(&b.block_id))
                        .collect()
                } else {
                    store
                        .blocks
                        .iter()
                        .filter(|b| b.session_id == s.session_id)
                        .collect()
                };
                let mut labels: Vec<(String, TargetRef)> = Vec::new();
                let mut ids: Vec<(String, TargetRef)> = Vec::new();
                for b in blocks {
                    let tref = block_ref(s, b);
                    if b.label.to_lowercase().starts_with(&pfx_lower) {
                        labels.push((b.label.clone(), tref.clone()));
                    }
                    let sid = short_id(b.block_id.as_str());
                    if sid.to_lowercase().starts_with(&pfx_lower) {
                        ids.push((sid, tref));
                    }
                }
                labels.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
                for (value, target) in labels {
                    completions.push(Completion {
                        value,
                        form: CompletionForm::Label,
                        target,
                    });
                }
                for (value, target) in ids {
                    completions.push(Completion {
                        value,
                        form: CompletionForm::Id,
                        target,
                    });
                }
            }
            TargetKind::Client | TargetKind::Unknown => {}
        }
    }

    Ok(TargetCompleteResponse { completions })
}
