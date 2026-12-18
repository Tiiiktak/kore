//! Immortal Native-PTY manager for Kore v2.
//!
//! Coordinates C99 `kore-pty-shim` detached PTY holders, monotonic byte rings,
//! native `kore-vt` emulators, CRC32 `VtStore` checkpoints, `/proc` coding-agent
//! detection, and resize leases.

pub mod binder;
pub mod manager;
pub mod ring;
pub mod shim;
pub mod store;

pub use manager::{BlockAttach, BlockEvent, CreateBlockOpts, PtyManager};
