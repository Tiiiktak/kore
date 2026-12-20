//! Immortal Native-PTY manager for Kore v2.
//!
//! Coordinates C99 `kore-pty-shim` detached PTY holders, monotonic byte rings,
//! native `kore-vt` emulators, CRC32 `VtStore` checkpoints, `/proc` coding-agent
//! detection, and resize leases.

pub mod agent_inject;
pub mod binder;
mod checkpoint;
#[cfg(target_os = "macos")]
pub(crate) mod macos_proc;
pub mod manager;
pub mod osc7577;
mod pump;
pub mod ring;
pub mod shim;
pub mod store;
mod types;

pub use agent_inject::{
    build_hook_event_osc, build_injected_env, detect_profile_from_command, format_osc7501,
    format_osc7577_signed, format_osc777, inspect_agent_integrations, install_agent_integrations,
    profile_by_kind, resolve_agent_profile, select_agent_profiles, uninstall_agent_integrations,
    AgentKind, AgentProfile, EnvInjectionContext, FileInstallState, HookEventSpec,
    IntegrationItemStatus, IntegrationReport, AGENT_PROFILES, CORE_AGENTS, KORE_SKILL_GUIDE,
    KORE_SKILL_STUB_V2,
};
pub use kore_vt::{CaptureFormat, CaptureOptions};
pub use manager::{BlockAttach, BlockEvent, CreateBlockOpts, PtyManager, ResolveBlockError};
pub use osc7577::{ProgramResumeRecord, ProgramResumeSummary};
pub use types::{CommandHistoryEntry, CommandHistorySnapshot, GlobalBlockEvent};

/// Runtime version string of the statically linked `libghostty-vt` engine.
pub fn vt_engine_version() -> &'static str {
    kore_vt::libghostty_version()
}
