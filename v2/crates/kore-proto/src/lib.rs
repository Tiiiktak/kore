//! Single source of truth for Kore v2 domain models, binary wire framing,
//! viewport-first snapshots, and constant-time token authentication.

pub mod auth;
pub mod endpoint;
pub mod fs_sec;
pub mod model;
pub mod object_model;
pub mod pairing;
pub mod qr;
pub mod terminal_event;
pub mod snapshot;
pub mod wire;

pub const PROTOCOL_VERSION: u32 = 2;
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
