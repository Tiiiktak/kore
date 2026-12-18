//! High-concurrency async host daemon for Kore v2 (`tokio` + `axum`).
//!
//! Serves local/LAN direct WebSocket v2 + full Workbench WebSocket v3 (`GHOSTSNP`) + REST APIs,
//! multi-host cluster federation (`--peer` / `--join`), AND optional outbound `kore-relay` tunnels.

pub mod cluster;
pub mod fs_api;
pub mod relay_client;
pub mod server;
pub mod state_store;
pub mod sysinfo;
pub mod web_api;
pub mod web_ws;
pub mod ws_mux;

pub use server::{serve, DaemonConfig, DaemonState};
