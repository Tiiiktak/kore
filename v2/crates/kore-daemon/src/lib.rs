//! High-concurrency async host daemon for Kore v2 (`tokio` + `axum`).
//!
//! Serves native `/api/v2/*` REST routes, ONE unified WS v2 multiplexer (`/ws`)
//! with 4-tier priority outbox and native `KORESNP1` viewport-first snapshots,
//! dual TCP + `0600` local UDS listeners, real TCP tunnels, real webhook notifications,
//! multi-host cluster federation, and dynamically controllable outbound `kore-relay` tunnels.

pub mod api;
pub mod auth;
pub mod boot;
pub mod cluster;
pub mod data_stream;
pub mod event_bus;
pub mod fs_api;
pub mod hosts_store;
pub mod idempotency;
pub mod identity;
pub mod keymap;
pub mod layout_tree;
pub mod metrics;
pub mod migrate;
pub mod model_store;
pub mod notify;
pub mod object_ops;
pub mod pairing;
pub mod relay_client;
pub mod runtime_state;
pub mod server;
pub mod share_store;
pub mod state_store;
pub mod sysinfo;
pub mod target;
pub mod tls;
pub mod tunnels;
pub mod uds;
pub mod ws;

pub use kore_pty::{acp, agent_inject, osc7577, vt_engine_version};
pub use server::{serve, serve_with_lock, spawn_uds_listener, DaemonConfig, DaemonState, IsLocalUds};
