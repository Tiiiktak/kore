//! High-concurrency async host daemon for Kore v2 (`tokio` + `axum`).
//!
//! Serves local/LAN direct WebSocket v2 + REST clients AND optionally connects
//! outbound to a public `kore-relay` server (zero inbound ports required).

pub mod relay_client;
pub mod server;
pub mod ws_mux;

pub use server::{serve, DaemonConfig, DaemonState};
