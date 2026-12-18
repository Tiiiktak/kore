//! Immortal Native-PTY manager for Kore v2.
//!
//! Coordinates C99 `kore-pty-shim` detached PTY holders, monotonic byte rings,
//! native `kore-vt` emulators, CRC32 `VtStore` checkpoints, `/proc` coding-agent
//! detection, and resize leases.

pub mod binder;
mod checkpoint;
pub mod manager;
mod pump;
pub mod ring;
pub mod shim;
pub mod store;
mod types;

pub use manager::{BlockAttach, BlockEvent, CreateBlockOpts, PtyManager};

/// Runtime version string of the statically linked `libghostty-vt` engine.
pub fn vt_engine_version() -> &'static str {
    kore_vt::libghostty_version()
}
