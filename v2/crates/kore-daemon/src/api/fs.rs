//! Hardened workspace filesystem & upload REST endpoints (`/api/v2/fs/*`, `/api/v2/upload`).

use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;

use axum::body::Bytes as AxumBytes;
use axum::extract::{DefaultBodyLimit, Extension, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{
    check_auth, parse_bool_q, pct_q, resolve_remote_peer_owner, TokenQ,
};
use crate::fs_api::{self, MAX_UPLOAD_OFFSET};
use crate::server::{DaemonState, IsLocalUds};
use crate::share_store::unix_now;

pub fn routes() -> Router<DaemonState> {
    let upload_route = Router::new()
        .route("/api/v2/upload", post(api_upload_file))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024));
    Router::new()
        .route("/api/v2/fs/roots", get(api_fs_roots))
        .route("/api/v2/fs/list", get(api_fs_list))
        .route("/api/v2/fs/read", get(api_fs_read))
        .route("/api/v2/fs/readb", get(api_fs_readb))
        .route("/api/v2/fs/search", get(api_fs_search))
        .route("/api/v2/fs/mkdir", post(api_fs_mkdir))
        .route("/api/v2/fs/write", post(api_fs_write))
        .route("/api/v2/fs/rename", post(api_fs_rename))
        .route("/api/v2/fs/delete", post(api_fs_delete))
        .route("/api/v2/fs/upload", post(api_fs_upload))
        .merge(upload_route)
}

fn current_block_cwds(st: &DaemonState) -> Vec<String> {
    st.pty.list_blocks().into_iter().map(|b| b.cwd).collect()
}

fn is_master_caller(st: &DaemonState, headers: &HeaderMap, is_uds: IsLocalUds, q_token: Option<&str>) -> bool {
    is_uds.0 || st.authorized_master(headers, q_token)
}

fn bad_req(e: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    let msg = e.to_string();
    let status = if msg.contains("forbidden") || msg.contains("symlink") {
        StatusCode::FORBIDDEN
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(json!({ "ok": false, "error": msg })))
}

#[derive(Deserialize)]
struct FsQ {
    #[serde(default)]
    node_ip: Option<String>,
    #[serde(default)]
    path: String,
    #[serde(default)]
    root: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    hidden: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    tail: Option<usize>,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    len: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    token: Option<String>,
}

async fn api_fs_roots(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<FsQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    let cwd_pick = parse_bool_q(q.cwd.as_deref());
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let qs = if cwd_pick { "?cwd=1" } else { "" };
            return st.cluster.proxy_get(&peer, &format!("/api/v2/fs/roots{qs}")).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let cwds = current_block_cwds(&st);
    let roots = tokio::task::spawn_blocking(move || fs_api::collect_roots(&cwds, cwd_pick))
        .await
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "ok": true, "roots": roots })))
}

async fn api_fs_list(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<FsQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    let hidden = parse_bool_q(q.hidden.as_deref());
    let cwd_pick = parse_bool_q(q.cwd.as_deref());
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let qs = format!(
                "/api/v2/fs/list?path={}{}{}",
                pct_q(&q.path),
                if hidden { "&hidden=1" } else { "" },
                if cwd_pick { "&cwd=1" } else { "" },
            );
            return st.cluster.proxy_get(&peer, &qs).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let cwds = current_block_cwds(&st);
    let path_str = q.path;
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, cwd_pick);
        let dir = fs_api::resolve_safe_path_guarded(&path_str, &roots, &rdir, is_owner, true, cwd_pick)?;
        let (entries, truncated) = fs_api::list_dir(&dir, hidden)?;
        Ok::<_, anyhow::Error>((dir.to_string_lossy().to_string(), entries, truncated))
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok((resolved, entries, truncated)) => (StatusCode::OK, Json(json!({ "ok": true, "path": resolved, "entries": entries, "truncated": truncated }))),
        Err(e) => bad_req(e),
    }
}

async fn api_fs_read(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<FsQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let tail_qs = q.tail.map(|t| format!("&tail={t}")).unwrap_or_default();
            return st.cluster.proxy_get(&peer, &format!("/api/v2/fs/read?path={}{tail_qs}", pct_q(&q.path))).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let cwds = current_block_cwds(&st);
    let (path_str, tail) = (q.path, q.tail);
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let p = fs_api::resolve_safe_path_guarded(&path_str, &roots, &rdir, is_owner, true, false)?;
        let out = fs_api::read_text_file(&p, tail)?;
        Ok::<_, anyhow::Error>((p.to_string_lossy().to_string(), out))
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok((resolved, r)) => (StatusCode::OK, Json(json!({
            "ok": true, "path": resolved, "content": r.text, "text": r.text,
            "binary": r.binary, "truncated": r.truncated, "size": r.size, "mtime": r.mtime,
        }))),
        Err(e) => bad_req(e),
    }
}

async fn api_fs_readb(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<FsQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    let len = q.len.unwrap_or(65_536);
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let qs = format!("/api/v2/fs/readb?path={}&offset={}&len={len}", pct_q(&q.path), q.offset);
            return st.cluster.proxy_get(&peer, &qs).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let cwds = current_block_cwds(&st);
    let (path_str, offset) = (q.path, q.offset);
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let p = fs_api::resolve_safe_path_guarded(&path_str, &roots, &rdir, is_owner, true, false)?;
        fs_api::read_file_range(&p, offset, len)
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(r) => (StatusCode::OK, Json(json!({
            "ok": true, "data": r.data_b64, "len": r.len, "size": r.size, "offset": r.offset, "eof": r.eof,
        }))),
        Err(e) => bad_req(e),
    }
}

async fn api_fs_search(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<FsQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    let limit = q.limit.unwrap_or(30);
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let qs = format!("/api/v2/fs/search?root={}&q={}&limit={limit}", pct_q(&q.root), pct_q(&q.q));
            return st.cluster.proxy_get(&peer, &qs).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let cwds = current_block_cwds(&st);
    let (root_str, query) = (q.root, q.q);
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let dir = fs_api::resolve_safe_path_guarded(&root_str, &roots, &rdir, is_owner, true, false)?;
        Ok::<_, anyhow::Error>(fs_api::search_dir(&dir, &query, limit))
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(items) => (StatusCode::OK, Json(json!({ "ok": true, "items": items }))),
        Err(e) => bad_req(e),
    }
}

async fn api_fs_mkdir(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => return st.cluster.proxy_post(&peer, "/api/v2/fs/mkdir", &body).await,
        Err(e) => return e,
        Ok(None) => {}
    }
    let path = body["path"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() {
        return bad_req("missing path");
    }
    let cwds = current_block_cwds(&st);
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let p = fs_api::resolve_safe_path_guarded(&path, &roots, &rdir, is_owner, false, false)?;
        fs::create_dir_all(&p)?;
        Ok::<_, anyhow::Error>(p.to_string_lossy().to_string())
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(resolved) => (StatusCode::OK, Json(json!({ "ok": true, "path": resolved }))),
        Err(e) => bad_req(e),
    }
}

const MAX_WRITE_BYTES: usize = 16 * 1024 * 1024;

async fn api_fs_write(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => return st.cluster.proxy_post(&peer, "/api/v2/fs/write", &body).await,
        Err(e) => return e,
        Ok(None) => {}
    }
    let path = body["path"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() {
        return bad_req("missing path");
    }
    let raw: Vec<u8> = if let Some(text) = body["content"].as_str().or_else(|| body["text"].as_str()) {
        text.as_bytes().to_vec()
    } else if let Some(b64) = body["data_b64"].as_str() {
        match B64.decode(b64) {
            Ok(bytes) => bytes,
            Err(e) => return bad_req(format!("invalid base64: {e}")),
        }
    } else {
        return bad_req("missing content, text, or data_b64");
    };
    if raw.len() > MAX_WRITE_BYTES {
        return bad_req("write payload exceeds 16 MiB limit");
    }
    let create_dirs = body["create_dirs"].as_bool().unwrap_or(false);
    let cwds = current_block_cwds(&st);
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let byte_len = raw.len();
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let roots = fs_api::collect_roots(&cwds, false);
        let dst = fs_api::resolve_safe_path_guarded(&path, &roots, &rdir, is_owner, false, false)?;
        if create_dirs {
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut f = fs_api::open_file_in_safe_dir_nofollow(&dst, true)?;
        f.write_all(&raw)?;
        Ok(dst.to_string_lossy().to_string())
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(resolved) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "path": resolved, "bytes": byte_len, "size": byte_len })),
        ),
        Err(e) => bad_req(e),
    }
}

async fn api_fs_rename(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => return st.cluster.proxy_post(&peer, "/api/v2/fs/rename", &body).await,
        Err(e) => return e,
        Ok(None) => {}
    }
    let from = body["path"].as_str().unwrap_or("").to_string();
    let to = body["dst"]
        .as_str()
        .or_else(|| body["new_path"].as_str())
        .or_else(|| body["to"].as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if from.trim().is_empty() || to.is_empty() {
        return bad_req("missing source or destination path");
    }
    let cwds = current_block_cwds(&st);
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let src = fs_api::resolve_safe_path_guarded(&from, &roots, &rdir, is_owner, true, false)?;
        let dst = fs_api::resolve_safe_path_guarded(&to, &roots, &rdir, is_owner, false, false)?;
        fs::rename(src, dst)?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(e) => bad_req(e),
    }
}

async fn api_fs_delete(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => return st.cluster.proxy_post(&peer, "/api/v2/fs/delete", &body).await,
        Err(e) => return e,
        Ok(None) => {}
    }
    let path = body["path"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() {
        return bad_req("missing path");
    }
    let cwds = current_block_cwds(&st);
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        fs_api::safe_delete_path_guarded(&path, &roots, &rdir, is_owner)
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(e) => bad_req(e),
    }
}

async fn api_fs_upload(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => return st.cluster.proxy_post(&peer, "/api/v2/fs/upload", &body).await,
        Err(e) => return e,
        Ok(None) => {}
    }
    let path = body["path"].as_str().unwrap_or("").trim().to_string();
    if path.is_empty() {
        return bad_req("missing path");
    }
    let data_b64 = body["data_b64"].as_str().or_else(|| body["data"].as_str()).unwrap_or("").to_string();
    let append = body["append"].as_bool().unwrap_or(false);
    let offset = body["offset"].as_u64();
    if offset.is_some_and(|off| off > MAX_UPLOAD_OFFSET) {
        return bad_req("upload offset exceeds limit");
    }
    let cwds = current_block_cwds(&st);
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let roots = fs_api::collect_roots(&cwds, false);
        let dst = fs_api::resolve_safe_path_guarded(&path, &roots, &rdir, is_owner, false, false)?;
        let raw = B64.decode(&data_b64)?;
        if append && offset.is_none() {
            let mut f = OpenOptions::new().create(true).append(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&dst)?;
            f.write_all(&raw)?;
        } else {
            let off = offset.unwrap_or(0);
            let mut f = OpenOptions::new().create(true).write(true).truncate(off == 0).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&dst)?;
            f.seek(SeekFrom::Start(off))?;
            f.write_all(&raw)?;
        }
        Ok(())
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(e) => bad_req(e),
    }
}

#[derive(Deserialize)]
struct UploadQ {
    #[serde(default)]
    node_ip: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn api_upload_file(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<UploadQ>,
    body: AxumBytes,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    let ct = headers.get(axum::http::header::CONTENT_TYPE).and_then(|h| h.to_str().ok()).unwrap_or("application/octet-stream").to_string();
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let qs = format!(
                "/api/v2/upload?filename={}{}{}",
                pct_q(q.filename.as_deref().unwrap_or("upload.bin")),
                q.cwd.as_deref().map(|c| format!("&cwd={}", pct_q(c))).unwrap_or_default(),
                q.name.as_deref().map(|n| format!("&name={}", pct_q(n))).unwrap_or_default(),
            );
            if ct.contains("application/json") {
                if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                    return st.cluster.proxy_post(&peer, &qs, &v).await;
                }
            }
            return st.cluster.proxy_raw_post(&peer, &qs, &ct, body.to_vec()).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }

    let (filename, mut cwd, raw_bytes, sess_name) = if ct.contains("application/json") {
        let Ok(v) = serde_json::from_slice::<Value>(&body) else { return bad_req("invalid json"); };
        match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), v["node_ip"].as_str()) {
            Ok(Some(peer)) => return st.cluster.proxy_post(&peer, "/api/v2/upload", &v).await,
            Err(e) => return e,
            Ok(None) => {}
        }
        let Ok(dec) = B64.decode(v["data_b64"].as_str().unwrap_or("")) else { return bad_req("invalid base64"); };
        (
            v["filename"].as_str().unwrap_or("upload.bin").to_string(),
            v["cwd"].as_str().filter(|s| !s.trim().is_empty()).map(String::from),
            dec,
            v["name"].as_str().map(String::from),
        )
    } else {
        (q.filename.unwrap_or_else(|| format!("paste-{}.bin", unix_now())), q.cwd.filter(|s| !s.trim().is_empty()), body.to_vec(), q.name)
    };
    if cwd.is_none() {
        if let Some(sname) = sess_name.as_deref() {
            cwd = st.pty.get_block(sname).map(|b| b.cwd);
        }
    }

    let cwds = current_block_cwds(&st);
    let rdir = st.runtime_dir.clone();
    let is_owner = is_master_caller(&st, &headers, is_uds, q.token.as_deref());
    let byte_len = raw_bytes.len();
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        fs_api::save_uploaded_file(&rdir, cwd.as_deref(), &roots, is_owner, &filename, &raw_bytes)
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(dst) => {
            let remote_path = dst.to_string_lossy().to_string();
            let escaped_path = fs_api::shell_escape_posix(&remote_path);
            (StatusCode::OK, Json(json!({ "ok": true, "remote_path": remote_path, "escaped_path": escaped_path, "size": byte_len, "bytes": byte_len })))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}
