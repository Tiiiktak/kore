//! Prometheus / JSON metrics scrape endpoint (`GET /metrics`).
//!
//! Auth matches every other daemon endpoint: local `0600` UDS requests bypass
//! token checks via `SO_PEERCRED`; TCP requests require the bearer header or
//! `?token=`. `?format=json` returns the deterministic JSON rendering, anything
//! else returns Prometheus text exposition format (`text/plain; version=0.0.4`).

use axum::extract::{Extension, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use kore_proto::{APP_VERSION, BUILD_COMMIT, BUILD_DIRTY};
use serde::Deserialize;

use crate::api::{check_auth, TokenQ};
use crate::metrics::global;
use crate::server::{DaemonState, IsLocalUds};

#[derive(Deserialize, Default)]
pub struct MetricsQuery {
    #[serde(flatten)]
    pub auth: TokenQ,
    #[serde(default)]
    pub format: Option<String>,
}

pub fn routes() -> Router<DaemonState> {
    Router::new().route("/metrics", get(metrics_handler))
}

/// Gauges computed at scrape time from live daemon state.
fn collect_gauges(st: &DaemonState) -> Vec<(&'static str, f64)> {
    let (sessions, windows, blocks) = st.model_store.read_locked(|store| {
        let sessions = store.sessions.len();
        let windows: usize = store.sessions.iter().map(|s| s.windows.len()).sum();
        let blocks = store.blocks.len();
        (sessions, windows, blocks)
    });
    vec![
        ("kore_sessions", sessions as f64),
        ("kore_windows", windows as f64),
        ("kore_blocks", blocks as f64),
        ("kore_clients", st.event_bus.client_count() as f64),
        ("kore_pty_blocks", st.pty.list_blocks().len() as f64),
    ]
}

fn build_info() -> [(&'static str, &'static str); 3] {
    [
        ("version", APP_VERSION),
        ("commit", BUILD_COMMIT),
        ("dirty", if BUILD_DIRTY { "true" } else { "false" }),
    ]
}

async fn metrics_handler(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<MetricsQuery>,
) -> Response {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.auth.token.as_deref()) {
        return e.into_response();
    }
    let gauges = collect_gauges(&st);
    let info = build_info();
    let metrics = global();
    let want_json = q
        .format
        .as_deref()
        .is_some_and(|f| f.trim().eq_ignore_ascii_case("json"));
    if want_json {
        let body = serde_json::to_string(&metrics.render_json(&gauges, &info))
            .unwrap_or_else(|_| "{}".to_string());
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response()
    } else {
        let body = metrics.render_prometheus(&gauges, &info);
        (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                "text/plain; version=0.0.4; charset=utf-8",
            )],
            body,
        )
            .into_response()
    }
}
